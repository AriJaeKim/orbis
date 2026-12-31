"""The legacy /api/* freeze, the sunset registry, and the release gates in tools/release.py."""

import contextlib
import datetime
import importlib.util
import io
import json
from pathlib import Path
import re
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

REGISTRY = json.loads((ROOT / gates.SUNSET_REGISTRY).read_text(encoding="utf-8"))
SOURCE = ROOT / gates.DAEMON_SOURCE
VERSION = (ROOT / "VERSION").read_text(encoding="utf-8").strip()
SUNSET_VERSION = "0.5.0"
SUNSET_DATE = "2027-06-30"
# Most aliases change only the namespace. Pin the exceptions so an unrelated but
# reachable v1 path cannot silently become the advertised successor.
RENAMED_ROUTES = {
    "/api/hooks/toggle": "/v1/hook-modules/toggle",
    "/api/thread": "/v1/threads",
}


def entry(path="/api/status", alias="/v1/status", version=SUNSET_VERSION, day=SUNSET_DATE):
    return {"path": path, "alias_of": alias, "sunset_version": version, "sunset_date": day}


def registry(*entries):
    return {"schema": 1, "routes": list(entries)}


def ledger(*names, surface="API route families", status="Built / Unwired"):
    return {surface: {status: sorted(names)}}


class TempDirTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def write(self, relative, text):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8", newline="\n")
        return path


class ApiFreezeTests(TempDirTest):
    def test_registry_is_well_formed(self):
        self.assertEqual(gates.registry_errors(REGISTRY), [])
        paths = [route["path"] for route in REGISTRY["routes"]]
        self.assertEqual(paths, sorted(set(paths)))
        for route in REGISTRY["routes"]:
            with self.subTest(route["path"]):
                self.assertTrue(route["alias_of"].startswith("/v1/"))
                self.assertRegex(route["sunset_version"], r"^\d+\.\d+\.\d+$")
                self.assertRegex(route["sunset_date"], r"^\d{4}-\d{2}-\d{2}$")

    def test_successors_and_sunset_schedule(self):
        for route in REGISTRY["routes"]:
            path = route["path"]
            with self.subTest(path):
                default = gates.CANONICAL_PREFIX + path.removeprefix(gates.LEGACY_PREFIX)
                self.assertEqual(route["alias_of"], RENAMED_ROUTES.get(path, default))
                self.assertEqual(route["sunset_version"], SUNSET_VERSION)
                self.assertEqual(route["sunset_date"], SUNSET_DATE)

    def test_native_clients_do_not_call_aliases_with_live_successors(self):
        pending = {r["path"] for r in REGISTRY["routes"] if not r.get("successor_live", True)}
        for crate in ("fw-cli", "fw-mcp"):
            with self.subTest(crate):
                paths = gates.legacy_routes(ROOT / "rust/crates" / crate / "src")
                self.assertEqual(set(paths) - pending, set())

    def test_tools_do_not_call_live_aliases(self):
        live = {r["path"] for r in REGISTRY["routes"] if r.get("successor_live", True)}
        for file in (ROOT / "tools").rglob("*"):
            if file.suffix not in {".py", ".cjs", ".cmd"}:
                continue
            paths = re.findall(r"/api/[a-z0-9_/-]+", file.read_text(encoding="utf-8"))
            with self.subTest(file=file):
                self.assertEqual(live.intersection(paths), set())

    def test_api_namespace_is_frozen_to_the_registry(self):
        served = set(gates.legacy_routes(SOURCE))
        listed = {route["path"] for route in REGISTRY["routes"]}
        self.assertEqual(
            sorted(served - listed), [],
            "/api/* is frozen. Add the route under /v1/ instead of extending docs/api_sunset.json.")
        self.assertEqual(
            sorted(listed - served), [],
            "Remove routes the daemon no longer serves from docs/api_sunset.json.")
        self.assertEqual(served, set())
        self.assertTrue(served.isdisjoint({
            "/api/hooks/", "/api/hooks/toggle",
            "/api/local-llm/config", "/api/local-llm/start",
            "/api/local-llm/status", "/api/local-llm/stop",
            "/api/prompt", "/api/status", "/api/thread", "/api/thread-output",
            "/api/threads/", "/api/threads",
        }))

    def test_successor_live_matches_the_served_v1_routes(self):
        canonical = set(gates.route_literals(SOURCE, "v1"))
        self.assertIn("/v1/status", canonical)
        for route in REGISTRY["routes"]:
            with self.subTest(route["path"]):
                self.assertEqual(route.get("successor_live", True), route["alias_of"] in canonical)

    def test_registry_rejects_missing_alias_and_invalid_versions(self):
        for field, value, message in (
            ("alias_of", None, "alias_of"),
            ("alias_of", "/api/status", "alias_of"),
            ("sunset_version", None, "sunset_version"),
            ("sunset_version", "0.5", "sunset_version"),
            ("sunset_version", "v0.5.0", "sunset_version"),
            ("sunset_version", "0.5.0-rc.1", "sunset_version"),
            ("sunset_version", "01.2.3", "sunset_version"),
            ("sunset_version", "0.05.0", "sunset_version"),
            ("sunset_version", "0.5.00", "sunset_version"),
            ("sunset_date", "30 Jun 2027", "sunset_date"),
            ("sunset_date", "2027-02-31", "sunset_date"),
            ("sunset_date", "2027-13-01", "sunset_date"),
            ("sunset_date", "20270630", "sunset_date"),
            ("sunset_date", "2027-06-30T00:00:00", "sunset_date"),
            ("path", "/v1/status", "path"),
            ("successor_live", "no", "successor_live"),
        ):
            with self.subTest(field=field, value=value):
                bad = entry()
                if value is None:
                    del bad[field]
                else:
                    bad[field] = value
                errors = gates.registry_errors(registry(bad))
                self.assertEqual(len(errors), 1, errors)
                self.assertIn(message, errors[0])
                with self.assertRaisesRegex(release.Stop, "invalid docs/api_sunset.json"):
                    gates.check_sunset(registry(bad), "0.1.0")
        self.assertIn("listed twice", gates.registry_errors(registry(entry(), entry()))[0])
        self.assertEqual(len(gates.registry_errors({"schema": 1})), 1)

    def test_a_new_api_route_in_daemon_source_is_detected(self):
        self.write("http.rs", (
            'const STATUS: &str = "/api/status";\n'
            '// "/api/in-a-comment" is prose.\n'
            'fn resource(path: &str) { matches!(path, "/v1/status" | "/api/brand-new"); }\n'
            '#[cfg(test)]\n'
            'mod tests {\n'
            '    fn probe() { let _ = "/api/only-in-a-test"; if true { } }\n'
            '}\n'
            'const AFTER_TESTS: &str = "/api/after/";\n'))
        self.write("http/route_tests.rs", 'const X: &str = "/api/test-file";\n')
        self.write("model_catalog.rs", 'const OLLAMA: &str = "/api/tags";\n')
        self.assertEqual(
            gates.legacy_routes(self.root), ["/api/after/", "/api/brand-new", "/api/status"])
        with self.assertRaisesRegex(release.Stop, r"frozen.*/api/after/, /api/brand-new$"):
            gates.check_sunset(registry(entry()), "0.1.0", gates.legacy_routes(self.root))

    def test_t3_ticket_client_paths_do_not_exempt_other_auth_routes(self):
        self.write("t3_chat/ws/client.rs", (
            'const TICKET_PATHS: [&str; 2] =\n'
            '    ["/api/auth/websocket-ticket/rpc", "/api/auth/websocket-ticket"];\n'))
        self.assertEqual(gates.legacy_routes(self.root), [])
        self.write("t3_chat/ws/route.rs", (
            'const NEW: [&str; 3] =\n'
            '    ["/api/auth/login", "/api/auth/websocket-ticket/", "/api/auth/websocket-ticket/new"];\n'))
        self.assertEqual(gates.legacy_routes(self.root), [
            "/api/auth/login", "/api/auth/websocket-ticket/", "/api/auth/websocket-ticket/new"])


class DeprecationHeaderTests(unittest.TestCase):
    def test_deprecation_header_is_an_rfc9745_date_before_every_sunset(self):
        source = (SOURCE / "http" / "api_sunset.rs").read_text(encoding="utf-8")
        self.assertNotIn('"true"', source)
        self.assertIn('format!("@{DEPRECATED_AT_UNIX_SECONDS}")', source)
        seconds = int(re.search(
            r"const DEPRECATED_AT_UNIX_SECONDS: i64 = ([0-9_]+);", source).group(1).replace("_", ""))
        deprecated = datetime.datetime.fromtimestamp(seconds, datetime.timezone.utc)
        self.assertEqual(deprecated.isoformat(), "2026-12-15T00:00:00+00:00")
        for route in REGISTRY["routes"]:
            with self.subTest(route["path"]):
                self.assertLess(deprecated.date(), datetime.date.fromisoformat(route["sunset_date"]))


class SunsetGateTests(unittest.TestCase):
    def test_release_before_the_sunset_version_passes(self):
        table = registry(entry(), entry("/api/threads", "/v1/threads", "0.6.0"))
        for version in ("0.3.3", "0.4.9", "0.4.99"):
            with self.subTest(version):
                self.assertEqual(gates.check_sunset(table, version, ["/api/status"]), 2)

    def test_release_at_or_past_the_sunset_version_is_refused(self):
        table = registry(entry(), entry("/api/threads", "/v1/threads", "0.6.0"))
        for version in ("0.5.0", "0.5.0-rc.1", "0.5.1", "0.5.99"):
            with self.subTest(version):
                with self.assertRaisesRegex(release.Stop, r"sunset of 1 legacy.*: /api/status$"):
                    gates.check_sunset(table, version)
        with self.assertRaisesRegex(release.Stop, r"sunset of 2 legacy.*/api/status, /api/threads$"):
            gates.check_sunset(table, "0.6.0")

    def test_removing_the_route_clears_the_sunset_refusal(self):
        self.assertEqual(gates.check_sunset(registry(), "9.0.0", []), 0)

    def test_the_checked_in_registry_allows_the_current_version(self):
        count = gates.check_sunset(REGISTRY, VERSION, gates.legacy_routes(SOURCE))
        self.assertEqual(count, len(REGISTRY["routes"]))
        self.assertEqual(count, 0)


class DebtGateTests(unittest.TestCase):
    def test_reduced_debt_passes(self):
        self.assertEqual(gates.check_debt(ledger("/v1/a"), ledger("/v1/a", "/v1/b")), (2, 1))

    def test_cleared_debt_passes(self):
        self.assertEqual(gates.check_debt(ledger(), ledger("/v1/a")), (1, 0))
        self.assertEqual(gates.check_debt(ledger(), ledger()), (0, 0))

    def test_unreduced_debt_is_refused(self):
        same = ledger("/v1/a", "/v1/b")
        for reason in (None, "", "   "):
            with self.subTest(reason=reason):
                with self.assertRaisesRegex(release.Stop, r"did not shrink.*\(2 entries\)"):
                    gates.check_debt(same, same, reason)

    def test_unchanged_debt_needs_an_explicit_reason(self):
        same = ledger("/v1/a")
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(gates.check_debt(same, same, "security hotfix only"), (1, 1))
        self.assertIn("accepted: security hotfix only", out.getvalue())

    def test_new_debt_is_refused_even_with_a_reason(self):
        cases = (
            (ledger("/v1/a", "/v1/c"), ledger("/v1/a", "/v1/b")),
            (ledger("/v1/a", status="Dead / Legacy"), ledger("/v1/a", "/v1/b")),
            (ledger("/v1/a", "/v1/b"), ledger("/v1/a")),
        )
        for current, previous in cases:
            with self.subTest(current=current):
                with self.assertRaisesRegex(release.Stop, "wiring debt grew"):
                    gates.check_debt(current, previous, "accepted anyway")

    def test_malformed_ledger_is_refused(self):
        for bad in ([], {"API": []}, {"API": {"Built / Unwired": "x"}}, {"API": {"Built / Unwired": [1]}}):
            with self.subTest(bad=bad):
                with self.assertRaises(release.Stop):
                    gates.debt_total(bad)

    def test_previous_release_tag_is_the_newest_older_release(self):
        tags = ["preview", "v0.1.3", "v0.2.0", "v0.3.0", "v0.10.0", "v0.3.0-rc.1", "vnext", "v00.9.0"]
        self.assertEqual(gates.previous_release_tag(tags, "0.3.3"), "v0.3.0")
        self.assertEqual(gates.previous_release_tag(tags, "0.3.0"), "v0.2.0")
        self.assertEqual(gates.previous_release_tag(tags, "1.0.0"), "v0.10.0")
        self.assertIsNone(gates.previous_release_tag(tags, "0.1.3"))


class ReleaseGateTests(TempDirTest):
    """The sunset and debt gates. tests/test_release_gates.py covers the artifact commit
    check and the freeze against the base registry, which are switched off here."""

    def setUp(self):
        super().setUp()
        for name in ("check_checkout", "check_freeze"):
            off = patch.object(gates, name)
            off.start()
            self.addCleanup(off.stop)
        self.write(gates.DAEMON_SOURCE + "/lib.rs", "")

    def package(self, table, debt):
        self.write("docs/api_sunset.json", json.dumps(table))
        self.write("docs/feature_wiring_debt.json", json.dumps(debt))

    def check(self, version, **kwargs):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            gates.check_release(str(self.root), version, "a" * 40, **kwargs)
        return out.getvalue()

    def git(self, *args):
        subprocess.run(
            ["git", "-c", "user.name=test", "-c", "user.email=test@example.invalid",
             "-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false", *args],
            cwd=self.root, check=True, capture_output=True)

    def tagged(self, tag, debt=None):
        """Commit the ledger (or its absence) and tag the commit as a release."""
        if not (self.root / ".git").exists():
            self.git("init", "-q")
        if debt is not None:
            self.write("docs/feature_wiring_debt.json", json.dumps(debt))
        self.write("VERSION", tag + "\n")
        self.git("add", "-A")
        self.git("commit", "-q", "-m", tag)
        self.git("tag", tag)

    def test_explicit_baseline_gates_the_release(self):
        self.package(registry(entry()), ledger("/v1/a"))
        baseline = self.write("previous.json", json.dumps(ledger("/v1/a", "/v1/b")))
        log = self.check("0.4.0", debt_baseline=str(baseline))
        self.assertIn("sunset 1 legacy /api routes, none due at 0.4.0", log)
        self.assertIn("debt   2 -> 1 entries", log)
        baseline.write_text(json.dumps(ledger("/v1/a")), encoding="utf-8")
        with self.assertRaisesRegex(release.Stop, "did not shrink"):
            self.check("0.4.0", debt_baseline=str(baseline))
        self.assertIn("accepted: docs only", self.check(
            "0.4.0", debt_baseline=str(baseline), allow_unchanged_debt_reason="docs only"))
        with self.assertRaisesRegex(release.Stop, "sunset of 1 legacy"):
            self.check("0.5.0", debt_baseline=str(baseline), allow_unchanged_debt_reason="docs only")

    def test_missing_registry_or_ledger_is_refused(self):
        with self.assertRaisesRegex(release.Stop, "cannot read sunset registry"):
            self.check("0.4.0")
        self.write("docs/api_sunset.json", json.dumps(registry()))
        with self.assertRaisesRegex(release.Stop, "cannot read wiring debt ledger"):
            self.check("0.4.0")

    def test_unlisted_route_in_the_package_source_is_refused(self):
        self.package(registry(entry()), ledger())
        self.write(gates.DAEMON_SOURCE + "/http.rs", 'const A: &str = "/api/status";\n')
        self.assertIn("no wiring debt left", self.check("0.4.0"))
        self.write(gates.DAEMON_SOURCE + "/http.rs", 'const A: &str = "/api/status-v2";\n')
        with self.assertRaisesRegex(release.Stop, "frozen.*/api/status-v2"):
            self.check("0.4.0")

    def test_previous_release_tag_supplies_the_baseline(self):
        self.write("docs/api_sunset.json", json.dumps(registry()))
        self.tagged("v0.1.0", ledger("/v1/a", "/v1/b"))
        with self.assertRaisesRegex(release.Stop, r"did not shrink.*\(2 entries\)"):
            self.check("0.2.0")
        self.write("docs/feature_wiring_debt.json", json.dumps(ledger("/v1/a", "/v1/b", "/v1/c")))
        with self.assertRaisesRegex(release.Stop, "wiring debt grew"):
            self.check("0.2.0")
        self.write("docs/feature_wiring_debt.json", json.dumps(ledger("/v1/a")))
        self.assertIn("debt   2 -> 1 entries since v0.1.0", self.check("0.2.0"))
        # A later tag replaces the baseline: one entry left, and it has to shrink again.
        self.tagged("v0.2.0")
        with self.assertRaisesRegex(release.Stop, r"did not shrink.*\(1 entries\)"):
            self.check("0.3.0")

    def test_first_release_after_the_ledger_was_added_sets_the_baseline(self):
        self.write("docs/api_sunset.json", json.dumps(registry()))
        self.tagged("v0.1.0")
        self.write("docs/feature_wiring_debt.json", json.dumps(ledger("/v1/a")))
        with self.assertRaisesRegex(release.Stop, "--allow-bootstrap-debt-baseline"):
            self.check("0.2.0")
        self.assertIn("v0.1.0 predates the ledger",
                      self.check("0.2.0", allow_bootstrap_debt_baseline=True))

    def test_without_an_older_release_tag_an_explicit_baseline_is_required(self):
        self.package(registry(), ledger("/v1/a"))
        self.git("init", "-q")
        with self.assertRaisesRegex(release.Stop, "pass --debt-baseline FILE"):
            self.check("0.2.0")

    def run_build(self, *extra):
        args = ["build", "--version", "1.0.0", "--key", str(self.root / "absent.seed"),
                "--artifacts", str(self.root), "--commit", "a" * 40, "--out", str(self.root / "out"), *extra]
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.object(release, "PKG", str(self.root)), \
                contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            return release.main(args), stdout.getvalue() + stderr.getvalue()

    def test_build_command_refuses_a_release_past_the_sunset_version(self):
        self.package(registry(entry(version="1.0.0")), ledger())
        code, log = self.run_build()
        self.assertEqual(code, 1)
        self.assertIn("release 1.0.0 is at or past the sunset of 1 legacy route(s)", log)
        self.assertFalse((self.root / "out").exists())

    def test_build_command_refuses_unreduced_debt_until_a_reason_is_given(self):
        self.package(registry(entry(version="2.0.0")), ledger("/v1/a"))
        baseline = self.write("previous.json", json.dumps(ledger("/v1/a")))
        code, log = self.run_build("--debt-baseline", str(baseline))
        self.assertEqual(code, 1)
        self.assertIn("remaining wiring debt did not shrink", log)
        self.assertFalse((self.root / "out").exists())
        # With a reason the gate passes and the build goes on to its next check, the signing seed.
        code, log = self.run_build(
            "--debt-baseline", str(baseline), "--allow-unchanged-debt-reason", "hotfix")
        self.assertIn("accepted: hotfix", log)
        self.assertNotIn("did not shrink", log)
        self.assertEqual(code, 1)
        self.assertIn("absent.seed", log)


if __name__ == "__main__":
    unittest.main()
