"""Tests for the expiring wiring waivers file and its checker."""

from datetime import date, timedelta
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import warnings

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "tools" / "check_wiring_waivers.py"
SPEC = importlib.util.spec_from_file_location("check_wiring_waivers", SCRIPT)
waivers = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(waivers)

TODAY = date(2026, 12, 15)


def waiver(days=30, **changes):
    row = {"id": "ui-export-button", "surface": "web/panel/export", "owner": "panel-team", "issue": "#412",
           "reason": "backend route lands next release", "expires_at": (TODAY + timedelta(days=days)).isoformat()}
    row.update(changes)
    return row


def document(*rows, **changes):
    doc = {"schema_version": 1, "max_waiver_days": 60, "warn_before_days": 7, "waivers": list(rows)}
    doc.update(changes)
    return doc


def codes(result, key="errors"):
    return [row["code"] for row in result[key]]


class DocumentChecks(unittest.TestCase):
    def check(self, *rows, **changes):
        return waivers.check_document(document(*rows, **changes), TODAY)

    def test_valid_waiver_passes_without_warning(self):
        result = self.check(waiver())
        self.assertEqual(result, {"ok": True, "errors": [], "warnings": [], "active": 1})

    def test_empty_list_passes(self):
        self.assertTrue(self.check()["ok"])

    def test_expired_waiver_fails_closed(self):
        result = self.check(waiver(days=-1))
        self.assertFalse(result["ok"])
        self.assertEqual(codes(result), ["waiver_expired"])
        self.assertEqual(result["errors"][0]["id"], "ui-export-button")
        self.assertEqual(result["active"], 0)

    def test_waiver_expiring_today_is_expired(self):
        result = self.check(waiver(days=0))
        self.assertEqual(codes(result), ["waiver_expired"])
        self.assertEqual(result["errors"][0]["days_left"], 0)

    def test_waiver_expiring_tomorrow_still_passes_with_warning(self):
        result = self.check(waiver(days=1))
        self.assertTrue(result["ok"])
        self.assertEqual(result["warnings"][0]["days_left"], 1)

    def test_missing_owner_fails_closed(self):
        row = waiver()
        del row["owner"]
        result = self.check(row)
        self.assertFalse(result["ok"])
        self.assertEqual(codes(result), ["missing_owner"])

    def test_missing_issue_fails_closed(self):
        row = waiver()
        del row["issue"]
        result = self.check(row)
        self.assertFalse(result["ok"])
        self.assertEqual(codes(result), ["missing_issue"])

    def test_empty_or_null_required_field_is_missing(self):
        for key in waivers.WAIVER_KEYS:
            for blank in ("", None):
                with self.subTest(key=key, blank=blank):
                    result = self.check(waiver(**{key: blank}))
                    self.assertFalse(result["ok"])
                    self.assertIn("missing_" + key, codes(result))

    def test_every_required_field_is_enforced(self):
        for key in waivers.WAIVER_KEYS:
            with self.subTest(key=key):
                row = waiver()
                del row[key]
                self.assertEqual(codes(self.check(row)), ["missing_" + key])

    def test_blank_owner_and_bad_issue_are_rejected(self):
        self.assertEqual(codes(self.check(waiver(owner="   "))), ["invalid_owner"])
        self.assertEqual(codes(self.check(waiver(owner=7))), ["invalid_owner"])
        for issue in ("later", "412", "http://example.test/1", "#0", 412):
            with self.subTest(issue=issue):
                self.assertEqual(codes(self.check(waiver(issue=issue))), ["invalid_issue"])
        for issue in ("#412", "example/repo#9", "https://example.test/issues/9"):
            with self.subTest(issue=issue):
                self.assertTrue(self.check(waiver(issue=issue))["ok"])

    def test_seven_day_warning_is_emitted(self):
        result = self.check(waiver(days=7))
        self.assertTrue(result["ok"])
        self.assertEqual(result["warnings"], [{
            "code": "waiver_expiring", "id": "ui-export-button", "days_left": 7, "owner": "panel-team",
            "issue": "#412", "expires_at": (TODAY + timedelta(days=7)).isoformat()}])
        self.assertEqual(result["active"], 1)

    def test_expiring_waivers_are_raised_as_python_warnings(self):
        result = self.check(waiver(days=7), waiver(id="sooner", days=2), waiver(id="later", days=8))
        self.assertEqual([(row["code"], row["id"], row["days_left"]) for row in result["warnings"]],
                         [("waiver_expiring", "ui-export-button", 7), ("waiver_expiring", "sooner", 2)])
        expected = ["wiring waiver sooner expires in 2 day(s) on 2026-12-17 (owner panel-team, issue #412)",
                    "wiring waiver ui-export-button expires in 7 day(s) on 2026-12-22 (owner panel-team, issue #412)"]
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            self.assertEqual(waivers.warn_expiring(result), expected)
            self.assertEqual(waivers.warn_expiring(self.check(waiver(days=8))), [])
        self.assertEqual([(entry.category, str(entry.message)) for entry in caught],
                         [(waivers.WaiverExpiringWarning, message) for message in expected])
        self.assertEqual(caught[0].filename, __file__)

    def test_no_warning_outside_the_window(self):
        self.assertEqual(self.check(waiver(days=8))["warnings"], [])

    def test_warning_window_follows_the_file(self):
        self.assertEqual(codes(self.check(waiver(days=10), warn_before_days=10), "warnings"), ["waiver_expiring"])
        self.assertEqual(self.check(waiver(days=3), warn_before_days=0)["warnings"], [])

    def test_term_longer_than_max_days_fails_closed(self):
        self.assertTrue(self.check(waiver(days=60))["ok"])
        result = self.check(waiver(days=61))
        self.assertEqual(codes(result), ["waiver_exceeds_max_days"])
        self.assertEqual(result["errors"][0]["max_waiver_days"], 60)

    def test_file_may_lower_but_never_raise_the_term(self):
        self.assertEqual(codes(self.check(waiver(days=31), max_waiver_days=30)), ["waiver_exceeds_max_days"])
        for value in (61, 0, -1, True, 60.0, "60", None):
            with self.subTest(value=value):
                self.assertEqual(codes(self.check(waiver(), max_waiver_days=value)), ["invalid_max_waiver_days"])

    def test_bad_warn_window_fails_closed(self):
        for value in (-1, 61, True, 7.0, None):
            with self.subTest(value=value):
                self.assertEqual(codes(self.check(warn_before_days=value)), ["invalid_warn_before_days"])

    def test_bad_dates_fail_closed(self):
        for value in ("2026-13-01", "2026-02-30", "15-12-2026", "2026-12-20T00:00:00Z", 20261220, "soon"):
            with self.subTest(value=value):
                self.assertEqual(codes(self.check(waiver(expires_at=value))), ["invalid_expires_at"])

    def test_unknown_fields_and_duplicate_ids_fail_closed(self):
        self.assertEqual(codes(self.check(waiver(renewed=True))), ["unknown_field"])
        self.assertEqual(codes(self.check(waiver(), waiver())), ["duplicate_id"])
        self.assertEqual(codes(self.check(waiver(id="Not An Id"))), ["invalid_id"])

    def test_one_bad_waiver_does_not_hide_another(self):
        result = self.check(waiver(), waiver(id="b", days=-3), waiver(id="c", owner=""))
        self.assertEqual(codes(result), ["waiver_expired", "missing_owner"])
        self.assertEqual(result["active"], 1)

    def test_expired_waiver_is_not_also_a_warning(self):
        self.assertEqual(self.check(waiver(days=-2))["warnings"], [])
        self.assertEqual(self.check(waiver(days=3, owner=""))["warnings"], [])

    def test_document_shape_fails_closed(self):
        for doc in ([], None, "x", {}, document(schema_version=2), document(schema_version=True),
                    document(waivers={}), document(waivers=None), document(extra=1), document("not a waiver")):
            with self.subTest(doc=doc):
                self.assertFalse(waivers.check_document(doc, TODAY)["ok"])
        doc = document()
        del doc["warn_before_days"]
        self.assertEqual(waivers.check_document(doc, TODAY)["errors"][0]["missing"], ["warn_before_days"])

    def test_default_date_is_utc_today(self):
        row = waiver(expires_at=(waivers.utc_today() + timedelta(days=30)).isoformat())
        self.assertTrue(waivers.check_document(document(row))["ok"])
        row = waiver(expires_at=waivers.utc_today().isoformat())
        self.assertEqual(codes(waivers.check_document(document(row))), ["waiver_expired"])


class FileChecks(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = Path(self.tmp.name) / "wiring_waivers.json"

    def write(self, text):
        self.path.write_text(text, encoding="utf-8", newline="\n")
        return waivers.check_file(self.path, TODAY)

    def test_missing_file_fails_closed(self):
        self.assertEqual(codes(waivers.check_file(self.path, TODAY)), ["waiver_file_missing"])

    def test_directory_is_unreadable(self):
        self.assertFalse(waivers.check_file(self.tmp.name, TODAY)["ok"])

    def test_malformed_json_fails_closed(self):
        for text in ("", "{", "[1,", '{"schema_version": NaN}',
                     '{"schema_version":1,"schema_version":1,"max_waiver_days":60,"warn_before_days":7,"waivers":[]}'):
            with self.subTest(text=text):
                self.assertEqual(codes(self.write(text)), ["waiver_file_malformed"])

    def test_oversized_file_fails_closed(self):
        self.assertEqual(codes(self.write(" " * (waivers.MAX_FILE_BYTES + 1))), ["waiver_file_too_large"])

    def test_valid_file_round_trips(self):
        result = self.write(json.dumps(document(waiver(), waiver(id="second", days=5))))
        self.assertTrue(result["ok"])
        self.assertEqual(result["active"], 2)
        self.assertEqual([row["id"] for row in result["warnings"]], ["second"])

    def test_report_prints_structured_lines(self):
        result = self.write(json.dumps(document(waiver(days=5), waiver(id="old", days=-1))))
        out = io.StringIO()
        waivers.report(result, out)
        rows = [json.loads(line) for line in out.getvalue().splitlines()]
        self.assertEqual([(row["level"], row["code"], row["id"]) for row in rows],
                         [("warning", "waiver_expiring", "ui-export-button"), ("error", "waiver_expired", "old")])
        self.assertTrue(all(row["check"] == "wiring_waivers" for row in rows))

    def run_cli(self, *args):
        return subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", str(SCRIPT), *args],
                              capture_output=True, text=True, encoding="utf-8", timeout=60)

    def test_cli_exit_codes_and_warning_output(self):
        self.path.write_text(json.dumps(document(waiver(days=5))), encoding="utf-8")
        ok = self.run_cli("--file", str(self.path), "--today", TODAY.isoformat(), "--json")
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertTrue(json.loads(ok.stdout)["ok"])
        self.assertEqual(json.loads(ok.stderr.strip())["code"], "waiver_expiring")
        late = self.run_cli("--file", str(self.path), "--today", (TODAY + timedelta(days=5)).isoformat())
        self.assertEqual(late.returncode, 1)
        self.assertIn("FAILED", late.stdout)
        self.assertEqual(json.loads(late.stderr.strip())["code"], "waiver_expired")
        self.assertEqual(self.run_cli("--file", str(self.path), "--today", "tomorrow").returncode, 2)
        self.assertEqual(self.run_cli("--file", str(self.path.with_name("absent.json"))).returncode, 1)


class CommittedFile(unittest.TestCase):
    def test_committed_waivers_are_valid_today(self):
        result = waivers.check_file()
        self.assertEqual(result["errors"], [])
        self.assertTrue(result["ok"])
        # A waiver in its last days still passes, so it is printed and raised as a warning, not dropped.
        waivers.report(result)
        self.assertEqual(len(waivers.warn_expiring(result)), len(result["warnings"]))
        self.assertEqual([row for row in result["warnings"]
                          if row["code"] != "waiver_expiring" or not 1 <= row["days_left"] <= 7], [])

    def test_committed_waivers_warn_through_their_last_seven_days(self):
        doc = json.loads(waivers.DEFAULT_FILE.read_text(encoding="utf-8"))
        rows = doc["waivers"] or [waiver()]
        for row in rows:
            expires = date.fromisoformat(row["expires_at"])
            for days, warned in ((8, []), (7, [row["id"]]), (1, [row["id"]])):
                with self.subTest(id=row["id"], days=days):
                    result = waivers.check_document(dict(doc, waivers=[row]), expires - timedelta(days=days))
                    self.assertEqual([found["id"] for found in result["warnings"]], warned)
                    self.assertEqual(result["errors"], [])

    def test_committed_file_declares_the_policy(self):
        doc = json.loads(waivers.DEFAULT_FILE.read_text(encoding="utf-8"))
        self.assertEqual(list(doc), list(waivers.TOP_KEYS))
        self.assertEqual((doc["schema_version"], doc["max_waiver_days"], doc["warn_before_days"]), (1, 60, 7))

    def test_standalone_run_checks_the_committed_file(self):
        done = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", str(SCRIPT)],
                              cwd=ROOT.parent, capture_output=True, text=True, encoding="utf-8", timeout=60)
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertIn("wiring waivers: ok", done.stdout)


if __name__ == "__main__":
    unittest.main()
