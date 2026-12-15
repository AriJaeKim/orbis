"""Fail-closed behaviour of tools/release_gates.py: the shrink-only /api/* freeze, the
artifact commit check, prefix-dispatched sub-actions and the wiring debt baseline."""

import contextlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location("release", ROOT / "tools" / "release.py")
release = importlib.util.module_from_spec(spec)
spec.loader.exec_module(release)
gates = sys.modules[release.check_release.__module__]

THREADS_DISPATCH = (
    'fn resource(path: &str) {\n'
    '    if let Some(rest) = path\n'
    '        .strip_prefix("/v1/threads/")\n'
    '        .or_else(|| path.strip_prefix("/api/threads/"))\n'
    '    {\n'
    '        if rest == "import-handoff" { return; }\n'
    '        if let Some(id) = rest.strip_suffix("/clear") { let _ = id; }\n'
    '%s'
    '    }\n'
    '    if let Some(rest) = path.strip_prefix("/v1/delegates/") {\n'
    '        let _ = rest.strip_suffix("/logs");\n'
    '    }\n'
    '}\n')


def entry(path="/api/status", alias="/v1/status", version="0.5.0", day="2027-06-30", **extra):
    return dict({"path": path, "alias_of": alias, "sunset_version": version, "sunset_date": day}, **extra)


def registry(*entries):
    return {"schema": 1, "routes": list(entries)}


def threads(*sub_actions):
    return entry("/api/threads/", "/v1/threads/", sub_actions=list(sub_actions))


def ledger(*names, surface="API route families", status="Built / Unwired"):
    return {surface: {status: sorted(names)}}


class RepoTest(unittest.TestCase):
    """A temporary git checkout laid out like the package."""

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.git("init", "-q", "-b", "main")

    def write(self, relative, text):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8", newline="\n")
        return path

    def git(self, *args):
        done = subprocess.run(
            ["git", "-c", "user.name=test", "-c", "user.email=test@example.invalid",
             "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", "-c", "core.autocrlf=false", *args],
            cwd=self.root, check=True, capture_output=True, encoding="utf-8")
        return done.stdout.strip()

    def commit(self, message="change", tag=None):
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)
        if tag:
            self.git("tag", tag)
        return self.git("rev-parse", "HEAD")

    def package(self, table=None, debt=None, source='const A: &str = "/api/status";\n'):
        if table is not None:
            self.write(gates.SUNSET_REGISTRY, json.dumps(table))
        if debt is not None:
            self.write(gates.DEBT_LEDGER, json.dumps(debt))
        if source is not None:
            self.write(gates.DAEMON_SOURCE + "/http.rs", source)

    def check(self, version, commit=None, **kwargs):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            gates.check_release(str(self.root), version, commit or self.git("rev-parse", "HEAD"), **kwargs)
        return out.getvalue()

    def pinned(self, table):
        """Make `table` the pinned initial registry for this test."""
        pin = patch.object(gates, "INITIAL_SHA256", gates.registry_digest(table))
        pin.start()
        self.addCleanup(pin.stop)


class FreezeTests(RepoTest):
    def test_adding_a_route_together_with_its_registry_entry_is_refused(self):
        self.package(registry(entry()), ledger())
        self.commit("base")
        self.git("checkout", "-q", "-b", "feature")
        grown = registry(entry(), entry("/api/brand-new", "/v1/brand-new"))
        self.package(grown, source='const A: &str = "/api/status";\nconst B: &str = "/api/brand-new";\n')
        head = self.commit("add a legacy route and list it")
        # The source and the registry agree, so only the freeze against the base catches it.
        self.assertEqual(gates.check_sunset(grown, "0.4.0", gates.legacy_routes(
            self.root / gates.DAEMON_SOURCE)), 2)
        with self.assertRaisesRegex(release.Stop, r"frozen.*lists entries that \w{40} does not.*: /api/brand-new$"):
            self.check("0.4.0", head)

    def test_a_registry_that_only_shrinks_passes(self):
        self.package(registry(entry(), entry("/api/old", "/v1/old")), ledger(),
                     source='const A: &str = "/api/status";\nconst B: &str = "/api/old";\n')
        self.commit("base")
        self.git("checkout", "-q", "-b", "feature")
        self.package(registry(entry()))
        self.commit("remove /api/old")
        self.assertIn("sunset 1 legacy /api routes", self.check("0.4.0"))

    def test_a_release_cut_from_the_default_branch_is_frozen_to_the_previous_release_tag(self):
        self.package(registry(entry()), ledger())
        self.commit("0.1.0", tag="v0.1.0")
        self.package(registry(entry(), entry("/api/brand-new", "/v1/brand-new")),
                     source='const A: &str = "/api/status";\nconst B: &str = "/api/brand-new";\n')
        self.commit("merged")
        self.assertEqual(gates.freeze_base_ref(str(self.root), "0.2.0"), "v0.1.0")
        with self.assertRaisesRegex(release.Stop, r"lists entries that v0\.1\.0 does not.*/api/brand-new$"):
            self.check("0.2.0")
        self.package(registry())
        self.write(gates.DAEMON_SOURCE + "/http.rs", "")
        self.commit("remove every legacy route")
        self.assertIn("sunset 0 legacy /api routes", self.check("0.2.0"))

    def test_without_a_base_registry_only_the_pinned_initial_registry_passes(self):
        self.commit("the base has no registry")
        self.git("checkout", "-q", "-b", "feature")
        self.package(registry(entry()), ledger())
        self.commit("first registry")
        base, origin = gates.load_freeze_base(str(self.root), "0.4.0")
        self.assertIsNone(base)
        self.assertRegex(origin, r"^[0-9a-f]{40}$")
        with self.assertRaisesRegex(release.Stop, "differs from the initial registry"):
            self.check("0.4.0")
        self.pinned(registry(entry()))
        self.assertIn("sunset 1 legacy /api routes", self.check("0.4.0"))
        self.package(registry(entry(), entry("/api/brand-new", "/v1/brand-new")))
        self.commit("grow")
        with self.assertRaisesRegex(release.Stop, r"lists entries that .* does not.*/api/brand-new"):
            self.check("0.4.0")

    def test_merge_checkout_finds_pinned_registry_on_second_parent(self):
        self.commit("before adoption")
        self.git("checkout", "-q", "-b", "feature")
        initial = registry(entry(), entry("/api/old", "/v1/old"))
        self.pinned(initial)
        self.package(initial, ledger())
        adopted = self.commit("adopt")
        self.package(registry(entry()))
        self.commit("shrink")
        self.git("checkout", "-q", "-b", "ci", "main")
        self.git("merge", "--no-ff", "-m", "PR merge", "feature")
        base = gates.load_freeze_base(str(self.root), "0.4.0")
        self.assertEqual(base, (initial, adopted))
        gates.check_freeze(registry(entry()), *base)
        with self.assertRaisesRegex(release.Stop, "brand-new"):
            gates.check_freeze(registry(entry("/api/brand-new", "/v1/brand-new")), *base)

    def test_outside_git_only_the_pinned_initial_registry_passes(self):
        outside = tempfile.TemporaryDirectory()
        self.addCleanup(outside.cleanup)
        self.assertEqual(gates.load_freeze_base(outside.name, "0.4.0"), (None, None))
        with self.assertRaisesRegex(release.Stop, "differs from the initial registry.*this checkout"):
            gates.check_freeze(registry(entry()))
        gates.check_freeze(registry())
        self.pinned(registry(entry()))
        gates.check_freeze(registry(entry()))

    def test_the_checked_in_registry_is_frozen_to_its_base(self):
        table = json.loads((ROOT / gates.SUNSET_REGISTRY).read_text(encoding="utf-8"))
        version = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
        gates.check_freeze(table, *gates.load_freeze_base(str(ROOT), version))

    def test_invalid_registries_are_refused_on_either_side(self):
        with self.assertRaisesRegex(release.Stop, "invalid docs/api_sunset.json"):
            gates.check_freeze({"schema": 1}, registry(entry()), "v0.1.0")
        with self.assertRaisesRegex(release.Stop, "invalid docs/api_sunset.json at v0.1.0"):
            gates.check_freeze(registry(entry()), {"routes": None}, "v0.1.0")
        self.write(gates.SUNSET_REGISTRY, "{ not json")
        self.commit("0.1.0", tag="v0.1.0")
        self.commit("next")
        with self.assertRaisesRegex(release.Stop, "at v0.1.0 is not valid JSON"):
            gates.load_freeze_base(str(self.root), "0.2.0")


class SubActionTests(RepoTest):
    def test_sub_actions_are_read_from_the_prefix_dispatch_block(self):
        self.package(source=THREADS_DISPATCH % '        let _ = rest.strip_suffix("/archive");\n')
        self.write(gates.DAEMON_SOURCE + "/cores.rs",
                   'fn suffix(path: &str) -> Option<&str> {\n'
                   '    let tail = path.strip_prefix("/api/cores/")?;\n'
                   '    if tail == "after-a-statement" { return None; }\n'
                   '    Some(tail)\n'
                   '}\n')
        self.assertEqual(gates.prefix_sub_actions(self.root / gates.DAEMON_SOURCE), {
            "/api/cores/": [],
            "/api/threads/": ["import-handoff", "{id}/archive", "{id}/clear"],
        })

    def test_the_checked_in_registry_pins_only_remaining_sub_actions(self):
        table = json.loads((ROOT / gates.SUNSET_REGISTRY).read_text(encoding="utf-8"))
        served = gates.prefix_sub_actions(ROOT / gates.DAEMON_SOURCE)
        self.assertNotIn("/api/threads/", served)
        pinned = {route["path"]: sorted(route["sub_actions"])
                  for route in table["routes"] if route.get("sub_actions")}
        self.assertEqual(pinned, {path: names for path, names in served.items() if names})

    def test_a_new_suffix_beneath_api_threads_is_refused(self):
        table = registry(threads("import-handoff", "{id}/clear"))
        self.package(table, ledger(), source=THREADS_DISPATCH % "")
        self.commit("base")
        self.pinned(table)
        self.assertIn("sunset 1 legacy /api routes", self.check("0.4.0"))
        self.package(source=THREADS_DISPATCH % '        let _ = rest.strip_suffix("/brand-new");\n')
        self.commit("new suffix")
        with self.assertRaisesRegex(release.Stop, r"sub-actions under /api/threads/ missing.*: \{id\}/brand-new\. "):
            self.check("0.4.0")

    def test_a_new_suffix_listed_in_the_registry_is_refused_by_the_freeze(self):
        self.package(registry(threads("import-handoff", "{id}/clear")), ledger(), source=THREADS_DISPATCH % "")
        self.commit("base")
        self.git("checkout", "-q", "-b", "feature")
        self.package(registry(threads("import-handoff", "{id}/clear", "{id}/brand-new")),
                     source=THREADS_DISPATCH % '        let _ = rest.strip_suffix("/brand-new");\n')
        self.commit("new suffix, listed")
        with self.assertRaisesRegex(release.Stop, r"lists entries that \w{40} does not.*: /api/threads/\{id\}/brand-new$"):
            self.check("0.4.0")

    def test_pinned_sub_actions_without_a_dispatch_block_are_refused(self):
        table = registry(threads("{id}/clear"))
        with self.assertRaisesRegex(release.Stop, "strip_prefix dispatch was not found"):
            gates.check_sunset(table, "0.4.0", ["/api/threads/"], {})
        self.assertEqual(gates.check_sunset(table, "0.4.0", ["/api/threads/"], {"/api/threads/": []}), 1)

    def test_registry_rejects_malformed_sub_actions(self):
        for bad in ("{id}/clear", [1], [""], ["{id}/clear", "{id}/clear"]):
            with self.subTest(bad=bad):
                errors = gates.registry_errors(registry(entry(sub_actions=bad)))
                self.assertEqual(len(errors), 1, errors)
                self.assertIn("sub_actions", errors[0])


class CheckoutTests(RepoTest):
    def test_the_checkout_has_to_be_the_artifact_commit(self):
        self.package(registry(), ledger())
        first = self.commit("first")
        gates.check_checkout(str(self.root), first)
        self.write("README.md", "outside the gate inputs\n")
        gates.check_checkout(str(self.root), first)
        second = self.commit("second")
        with self.assertRaisesRegex(release.Stop, "is at commit %s, not the artifact commit %s" % (second, first)):
            gates.check_checkout(str(self.root), first)
        with self.assertRaisesRegex(release.Stop, "not the artifact commit"):
            self.check("0.4.0", first)

    def test_gate_inputs_that_differ_from_the_commit_are_refused(self):
        self.write(".gitignore", "ignored.rs\n")
        self.package(registry(entry(version="0.4.0")), ledger())
        head = self.commit("expired route")
        with self.assertRaisesRegex(release.Stop, "sunset of 1 legacy"):
            self.check("0.4.0", head)
        # A stale or edited tree must not approve the commit's binaries.
        self.package(registry(), source="")
        with self.assertRaisesRegex(release.Stop, "(?s)gate inputs differ from the artifact commit.*api_sunset.json"):
            self.check("0.4.0", head)
        self.git("checkout", "-q", "--", ".")
        for name in ("untracked.rs", "ignored.rs"):
            with self.subTest(name):
                extra = self.write(gates.DAEMON_SOURCE + "/" + name, "")
                with self.assertRaisesRegex(release.Stop, "(?s)gate inputs differ.*" + name):
                    gates.check_checkout(str(self.root), head)
                extra.unlink()
        gates.check_checkout(str(self.root), head)

    def test_a_commit_that_is_not_a_full_sha_or_a_missing_checkout_is_refused(self):
        head = self.commit("first")
        for bad in (None, "", "HEAD", head[:12], head.upper(), head + "\n"):
            with self.subTest(bad=bad):
                with self.assertRaisesRegex(release.Stop, "40-character"):
                    gates.check_checkout(str(self.root), bad)
        outside = tempfile.TemporaryDirectory()
        self.addCleanup(outside.cleanup)
        with self.assertRaisesRegex(release.Stop, "need the git checkout of the artifact commit"):
            gates.check_checkout(outside.name, head)

    def test_missing_daemon_source_is_refused(self):
        self.package(registry(), ledger(), source=None)
        self.commit("no daemon source")
        with self.assertRaisesRegex(release.Stop, "daemon source .* is missing"):
            self.check("0.4.0")
        self.write(gates.DAEMON_SOURCE + "/notes.txt", "no rust here\n")
        self.commit("a source folder without rust")
        with self.assertRaisesRegex(release.Stop, "daemon source .* is missing"):
            self.check("0.4.0")


class DebtBaselineTests(RepoTest):
    def test_a_null_or_malformed_baseline_is_refused(self):
        self.package(registry(), ledger("/v1/a"), source="")
        self.commit("release")
        for text, message in (
            ("null", "must be a JSON object"),
            ("[]", "must be a JSON object"),
            ('"x"', "must be a JSON object"),
            ("{ not json", "cannot read wiring debt baseline"),
            ('{"API": []}', "must be an object"),
            ('{"API": {"Built / Unwired": ["/v1/a", "/v1/a"]}}', "lists entries twice"),
        ):
            with self.subTest(text=text):
                baseline = self.root.parent / (self.root.name + "-baseline.json")
                baseline.write_text(text, encoding="utf-8")
                self.addCleanup(baseline.unlink, missing_ok=True)
                with self.assertRaisesRegex(release.Stop, message):
                    self.check("0.4.0", debt_baseline=str(baseline))

    def test_a_null_or_malformed_ledger_at_the_previous_tag_is_refused(self):
        self.package(registry(), source="")
        for text, tag, version, message in (
            ("null", "v0.1.0", "0.2.0", "from v0.1.0 must be a JSON object"),
            ("{ not json", "v0.2.0", "0.3.0", "at v0.2.0 is not valid JSON"),
        ):
            with self.subTest(text=text):
                self.write(gates.DEBT_LEDGER, text)
                self.commit(tag, tag=tag)
                self.package(debt=ledger("/v1/a"), source="")
                self.commit("next")
                with self.assertRaisesRegex(release.Stop, message):
                    self.check(version)

    def test_a_previous_tag_without_a_ledger_needs_the_bootstrap_flag(self):
        self.package(registry(), source="")
        self.commit("0.1.0", tag="v0.1.0")
        self.package(debt=ledger("/v1/a"), source="")
        self.commit("add the ledger")
        with self.assertRaisesRegex(release.Stop, r"v0\.1\.0 predates .*--allow-bootstrap-debt-baseline"):
            self.check("0.2.0")
        log = self.check("0.2.0", allow_bootstrap_debt_baseline=True)
        self.assertIn("1 entries; v0.1.0 predates the ledger", log)
        # The flag does not excuse a baseline that exists.
        self.commit("0.2.0", tag="v0.2.0")
        with self.assertRaisesRegex(release.Stop, "did not shrink"):
            self.check("0.3.0", allow_bootstrap_debt_baseline=True)

    def test_build_command_takes_the_bootstrap_flag_and_the_artifact_commit(self):
        self.package(registry(), source="")
        self.commit("0.1.0", tag="v0.1.0")
        self.package(debt=ledger("/v1/a"), source="")
        head = self.commit("add the ledger")

        def build(commit, *extra):
            args = ["build", "--version", "0.2.0", "--key", str(self.root / "absent.seed"),
                    "--artifacts", str(self.root), "--commit", commit, "--out", str(self.root / "out"), *extra]
            stdout, stderr = io.StringIO(), io.StringIO()
            with patch.object(release, "PKG", str(self.root)), \
                    contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                return release.main(args), stdout.getvalue() + stderr.getvalue()

        code, log = build(head)
        self.assertEqual(code, 1)
        self.assertIn("--allow-bootstrap-debt-baseline", log)
        code, log = build("b" * 40, "--allow-bootstrap-debt-baseline")
        self.assertEqual(code, 1)
        self.assertIn("not the artifact commit", log)
        # With the flag and the right commit the gates pass and the build stops at the signing seed.
        code, log = build(head, "--allow-bootstrap-debt-baseline")
        self.assertEqual(code, 1)
        self.assertIn("this release sets the baseline", log)
        self.assertIn("absent.seed", log)
        self.assertFalse((self.root / "out").exists())


class DebtLedgerTests(unittest.TestCase):
    def test_duplicate_entries_are_refused(self):
        twice = {"API route families": {"Built / Unwired": ["/v1/a", "/v1/b", "/v1/a"]}}
        with self.assertRaisesRegex(release.Stop, r"Built / Unwired lists entries twice: /v1/a$"):
            gates.debt_total(twice)
        # Padding the previous ledger with a duplicate must not fake a reduction.
        with self.assertRaisesRegex(release.Stop, "lists entries twice"):
            gates.check_debt(ledger("/v1/a", "/v1/b"), twice)
        with self.assertRaisesRegex(release.Stop, "lists entries twice"):
            gates.check_debt(twice, ledger("/v1/a", "/v1/b", "/v1/c"))

    def test_malformed_release_tags_and_versions_do_not_raise_value_error(self):
        tags = ["v01.2.3", "v0.01.0", "v0.1.00", "v0.1.0", "v1.2", "v", "vv0.1.0", "v0.1.0-rc.1", "0.1.5"]
        self.assertEqual(gates.previous_release_tag(tags, "0.2.0"), "v0.1.0")
        self.assertIsNone(gates.previous_release_tag(["v01.2.3", "v00.0.1"], "9.0.0"))
        for bad in ("01.2.3", "1.2", "", None):
            with self.subTest(bad=bad):
                with self.assertRaisesRegex(release.Stop, "not a version"):
                    gates.previous_release_tag(tags, bad)
                with self.assertRaisesRegex(release.Stop, "not a version"):
                    gates.check_sunset(registry(), bad)


if __name__ == "__main__":
    unittest.main()
