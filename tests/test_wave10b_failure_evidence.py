"""Separate runner failures from real red/green test evidence."""

import json
import subprocess
import time
import unittest
from unittest import mock

if __package__:
    from .test_wave10b_guardrails import GuardrailRepository, PYTHON, mutation, verify
else:
    from test_wave10b_guardrails import GuardrailRepository, PYTHON, mutation, verify


class SigningPrerequisiteTests(GuardrailRepository):
    def test_signing_requires_protected_gate_and_binds_only_the_applied_base_overlay(self):
        name = "tools/verify_suites.py"
        base = self._commit({name: "# base"})
        head = self._commit({name: "# changed"})
        receipt = self.tmp / "signed.json"
        xml = '<testsuite tests="1" failures="0" errors="0" skipped="0"><testcase name="ok"/></testsuite>'
        code = (f"import pathlib,sys; assert pathlib.Path({name!r}).read_text() == '# base'; "
                f"pathlib.Path(sys.argv[1]).write_text({xml!r})")
        args = self._base_args(sabotage_diff_base=base, signed_junit_receipt=receipt,
                               signed_junit_cmd_json=json.dumps([*PYTHON, "-c", code, "{junit}"]))
        kwargs = dict(root=self.repo, head_sha=head, env={"ORBIS_TEST_KEY": "aa" * 32})
        with mock.patch.object(verify, "run_signed_junit_gate") as signer:
            rows, _ = verify.run_guardrail_checks(args, **kwargs)
            self.assertEqual([r["returncode"] for r in rows], [0, 1, 1])
            signer.assert_not_called()
        self.assertFalse(receipt.exists())
        blocked, _ = verify.run_guardrail_checks(
            args, root=self.repo, head_sha=head,
            env={"ORBIS_SAFETY_GUARDRAILS_PROTECTED_PATH_OVERLAY_AND_DIFF_GATE": "0"})
        self.assertEqual(blocked[-1]["status"], "blocked")
        self.assertFalse(receipt.exists())
        args.sabotage_waivers = self.tmp / "waivers.json"
        args.sabotage_waivers.write_text(json.dumps({"waivers": [dict(
            base_sha=base, head_sha=head, file=name, rule="protected_path",
            approved_by="reviewer@example.org")]}))
        rows, _ = verify.run_guardrail_checks(args, **kwargs, prerequisites_ok=False)
        self.assertEqual(rows[-1]["status"], "blocked")
        self.assertFalse(receipt.exists())
        rows, _ = verify.run_guardrail_checks(args, **kwargs, deadline=time.monotonic() + 30)
        self.assertEqual(rows[-1]["returncode"], 0, rows)
        identity = json.loads(receipt.read_bytes())["identity"]
        self.assertEqual(identity["protected_paths_sha256"],
                         verify.overlay_guard.protected_paths_sha256(self.repo, base, head, [name]))
        self.assertEqual((self.repo / name).read_text(), "# changed")
        self.assertEqual(self._git("status", "--porcelain"), "")

    def test_supplemental_subprocesses_share_deadline_and_cancellation(self):
        args = self._base_args(sabotage_diff_base="a" * 40, signed_junit_receipt=self.tmp / "receipt",
                               mutation_target="guard.py", mutation_cmd_json='["unused"]')
        abort = verify.suites.Abort()
        for cancelled in (False, True):
            if cancelled:
                abort.cancel()
            with mock.patch.object(subprocess, "Popen") as launch:
                rows, _ = verify.run_guardrail_checks(
                    args, root=self.repo, head_sha="b" * 40, env={}, abort=abort,
                    deadline=time.monotonic() + (60 if cancelled else -1))
                self.assertTrue(all(row["returncode"] for row in rows))
                launch.assert_not_called()
        self.assertFalse(args.signed_junit_receipt.exists())
        start = time.monotonic()
        runner = verify.suites.GuardrailRunner(start + 0.3, None, verify._launch)
        with self.assertRaises(TimeoutError):
            runner.run([*PYTHON, "-c", "import time; time.sleep(30)"])
        self.assertLess(time.monotonic() - start, 10)


class FailureEvidenceTests(unittest.TestCase):
    def test_receipts_require_positive_evidence_on_both_sides(self):
        red = {"exit_code": 1, "failed": 1}
        green = {"exit_code": 0, "passed": 1, "failed": 0}
        for before, after in (
            ({"exit_code": 1}, {"exit_code": 0}),
            ({"exit_code": 1}, green),
            ({"exit_code": 1, "status": "FAIL", "parsed_counts": None}, green),
            (red, {"exit_code": 0}),
            (red, {"exit_code": 0, "status": "PASS", "parsed_counts": None}),
            (red, {"exit_code": 0, "passed": 1}),
            (red, dict(green, failed=None)),
            (red, {"exit_code": 0, "collected": 2, "skipped": 1, "failed": 0}),
        ):
            with self.subTest(before=before, after=after):
                report = mutation.verify_fail_before_pass_after(before, after)
                self.assertFalse(report["ok"])
                self.assertEqual(report["status"], "INVALID")
        self.assertTrue(mutation.verify_fail_before_pass_after(red, green)["ok"])

    def test_explicit_receipt_status_on_either_side(self):
        for status, expected in (
            (" blocked ", "BLOCKED"), (" NO_CHANGE\t", "NO_CHANGE"),
            ("TIMEOUT", "INVALID"), ("CANCELLED", "INVALID"),
            ("", "INVALID"), (None, "INVALID"), ("unknown", "INVALID"),
        ):
            for side in (0, 1):
                with self.subTest(status=status, side=side):
                    pair = [{"exit_code": 1, "failed": 1}, {"exit_code": 0, "passed": 1, "failed": 0}]
                    pair[side]["status"] = status
                    report = mutation.verify_fail_before_pass_after(*pair)
                    self.assertFalse(report["ok"])
                    self.assertEqual(report["status"], expected)

        report = mutation.verify_fail_before_pass_after(
            {"exit_code": 1, "failed": 1, "status": " failed "},
            {"exit_code": 0, "passed": 1, "failed": 0, "status": " ok "},
        )
        self.assertTrue(report["ok"])

    def test_node_file_crash_is_not_a_test_failure(self):
        tap = "# tests 1\n# pass 0\n# fail 1\n"
        spec = "ℹ tests 1\nℹ pass 0\nℹ fail 1\n✖ failing tests:\n"
        fail = "not ok 1 - example\n  ---\n  failureType: 'testCodeFailure'\n"
        for output, expected in (
            (tap, False),
            (fail + "  exitCode: 1\n  code: 'ERR_TEST_FAILURE'\n  ...\n" + tap, False),
            (fail + "  signal: SIGTERM\n  ...\n" + tap, False),
            (fail + "  error: 'init boom'\n  code: 'ERR_TEST_FAILURE'\n  stack: |-\n    file:///broken.mjs:1:7\n  ...\n" + tap, False),
            ("not ok 1 - AssertionError helper\n  ---\n  failureType: 'testCodeFailure'\n"
             "  error: 'TestContext.init boom'\n  code: 'ERR_TEST_FAILURE'\n"
             "  stack: |-\n    file:///broken.mjs:1:7\n  ...\n" + tap, False),
            (fail + "  error: |-\n    init failed\n    stack: AssertionError\n"
             "  code: 'ERR_TEST_FAILURE'\n  stack: |-\n    file:///broken.mjs:1:7\n  ...\n" + tap, False),
            (fail + "  error: |-\n    init failed\n    operator: eq\n"
             "  code: 'ERR_TEST_FAILURE'\n  stack: |-\n    file:///broken.mjs:1:7\n  ...\n" + tap, False),
            (fail + "  error: |-\n    init failed\n    name: AssertionError\n"
             "  code: 'ERR_TEST_FAILURE'\n  stack: |-\n    file:///broken.mjs:1:7\n  ...\n" + tap, False),
            (fail + "  error: |-\n    init failed\n    code: ERR_ASSERTION\n"
             "  code: 'ERR_TEST_FAILURE'\n  stack: |-\n    file:///broken.mjs:1:7\n  ...\n" + tap, False),
            ("not ok 1 - nested\n  ---\n  error: |-\n    failureType: 'testCodeFailure'\n"
             "  code: 'ERR_ASSERTION'\n  ...\n" + tap, False),
            (fail + "  error: |-\n    not ok 2 - fake\n      ---\n"
             "      failureType: 'testCodeFailure'\n      operator: eq\n      ...\n"
             "  code: 'ERR_TEST_FAILURE'\n  stack: |-\n    file:///broken.mjs:1:7\n  ...\n" + tap, False),
            (fail + "  error: |-\n    expected clean output\n    code: ERR_MODULE_NOT_FOUND\n"
             "    name: TypeError\n  code: 'ERR_ASSERTION'\n  ...\n" + tap, True),
            (fail + "  error: 'Error: TypeError: expected clean output'\n"
             "  code: 'ERR_ASSERTION'\n  name: 'AssertionError'\n  ...\n" + tap, True),
            (spec + "test at file.js:1:1\n✖ file.js\n  'test failed'\n", False),
            (spec + "test at file.js:1:1\n✖ guard\n  SyntaxError: bad\n    at TestContext.run\n", False),
            (fail + "  code: 'ERR_ASSERTION'\n  ...\n" + tap, True),
            (fail + "  error: 'guard rejected'\n  stack: |-\n    TestContext.run (guard.js:4:5)\n  ...\n" + tap, True),
            (spec + "test at file.js:3:1\n✖ example\n  AssertionError [ERR_ASSERTION]: bad\n", True),
        ):
            with self.subTest(output=output):
                counts = mutation.checks.parse_test_output(output)
                self.assertIsNotNone(counts)
                self.assertEqual(mutation.checks.classify_nonzero(1, counts, "mutant")[0], expected)
                pair = mutation.verify_fail_before_pass_after(
                    {"exit_code": 1, "parsed_counts": counts}, {"exit_code": 0, "passed": 1, "failed": 0},
                )
                self.assertEqual(pair["ok"], expected)

    def test_node_tap_in_test_crashes_do_not_kill_mutants(self):
        tap = (
            "TAP version 13\n# Subtest: guard\nnot ok 1 - guard\n  ---\n"
            "  type: 'test'\n  location: 'guard.test.js:4:1'\n  failureType: 'testCodeFailure'\n"
            "{}\n  stack: |-\n    TestContext.<anonymous> (guard.test.js:5:9)\n"
            "    Test.runInAsyncScope (node:async_hooks:227:14)\n  ...\n"
            "1..1\n# tests 1\n# suites 0\n# pass 0\n# fail 1\n# cancelled 0\n# skipped 0\n# todo 0\n"
        )
        for detail in (
            "  error: 'Unexpected token ;'\n  code: 'ERR_TEST_FAILURE'\n  name: 'SyntaxError'",
            "  error: 'guard is not defined'\n  code: 'ERR_TEST_FAILURE'\n  name: 'ReferenceError'",
            "  error: 'Unknown file extension'\n  code: 'ERR_UNKNOWN_FILE_EXTENSION'",
            "  error: 'Failed to import guard'\n  code: 'ERR_MODULE_NOT_FOUND'",
            "  error: |-\n    Cannot find module './guard'\n    Require stack:\n    - guard.test.js",
            "  error: \"Cannot find package 'guard' imported from guard.test.js\"",
            "  error: 'Load failed'\n  code: 'MODULE_NOT_FOUND'",
        ):
            with self.subTest(detail=detail):
                counts = mutation.checks.parse_test_output(tap.format(detail))
                self.assertEqual((counts["failed"], counts["errored"]), (0, 1))
                self.assertEqual(mutation.checks.classify_nonzero(1, counts, "mutant")[1], "INVALID")

    def test_assertion_does_not_mask_a_later_load_crash(self):
        output = (
            "TAP version 13\nnot ok 1 - check\n  ---\n  failureType: 'testCodeFailure'\n"
            "  code: 'ERR_ASSERTION'\n  ...\nnot ok 2 - load\n  ---\n  failureType: 'testCodeFailure'\n"
            "  error: 'bad export'\n  stack: |-\n    Module._load (node:internal/modules/cjs/loader:1316:12)\n"
            "  ...\n1..2\n# tests 2\n# pass 0\n# fail 2\n"
        )
        counts = mutation.checks.parse_test_output(output)
        self.assertEqual(mutation.checks.classify_nonzero(1, counts, "mutant")[1], "INVALID")

    def test_diff_gate_requires_clean_report_for_requested_commits(self):
        base, head = "a" * 40, "b" * 40
        clean = dict(ok=True, enabled=True, violations=[], base_sha=base, head_sha=head)
        for payload in (
            dict(ok=True, enabled=True),
            *({k: v for k, v in clean.items() if k != missing} for missing in ("violations", "base_sha", "head_sha")),
            dict(clean, violations=None), dict(clean, violations={}), dict(clean, violations=["violation"]),
            dict(clean, base_sha=head), dict(clean, head_sha=base), clean,
        ):
            with self.subTest(payload=payload), mock.patch.object(verify.subprocess, "run") as run:
                run.return_value = mock.Mock(returncode=0, stdout=json.dumps(payload))
                result = verify.run_sabotage_diff_gate(verify.ROOT, base, head)
                self.assertEqual(result["returncode"], int(payload != clean))
                self.assertEqual(result["failed"], int(payload != clean))
