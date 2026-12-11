"""Focused tests for the standalone Fleet Watch gate receipt checker."""

import errno
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from types import SimpleNamespace
from unittest.mock import patch

sys.dont_write_bytecode = True

SCRIPT = Path(__file__).resolve().parents[1] / "tools" / "gate_receipt.py"
SPEC = importlib.util.spec_from_file_location("gate_receipt", SCRIPT)
gate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gate)

HEAD = "a" * 40
OTHER_HEAD = "b" * 40
TEST_ID = "test_sample.TestChecks.test_first"
DISCOVERY_ERROR_ID = "unittest.loader._FailedTest.test_example"
MODULE_NAMES = {"core": "unittest discovery", "gui": "tests/gui/test_sample.py",
                "integration": "tests/test_integration.py"}
NOW = 1_800_000_000_000_000_000
SECOND = 1_000_000_000
FIELDS = {"status", "last_test", "progress_age_s", "receipt_status", "head", "dirty", "suite_scope", "error"}
CORE_SCOPE = {"kind": "partial", "selected_suites": ["core"], "module_counts": {"core": 1}, "changed_gui": False}




def module(suite, status="passed", **details):
    counts = {"ran": 1, "failed": 0, "skipped": 0} if status == "passed" else {"ran": 0, "failed": 1, "skipped": 0}
    attempt = dict(status=status, seconds=1.25, returncode=0 if status == "passed" else 1, **counts, **details)
    return dict(suite=suite, name=MODULE_NAMES[suite], status=status, seconds=1.25, attempts=[attempt], **counts)


class GateReceiptTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name).resolve()
        self.progress = self.folder / "progress.log"
        self.receipt = self.folder / "receipt.json"

    def write_progress(self, data=None, *, at=NOW - SECOND):
        self.progress.write_bytes(data if data is not None else f"{TEST_ID}\n".encode("ascii"))
        os.utime(self.progress, ns=(at, at))

    def write_receipt(self, *, selected=("core",), modules=None, **updates):
        # The verifier aggregates the final attempt for each selected module.
        if modules is None:
            modules = [module(suite) for suite in selected]
        suites = {suite: {key: sum(item[key] for item in modules if item["suite"] == suite)
                          for key in ("ran", "failed", "skipped")} for suite in selected}
        report = dict(head=HEAD, dirty=False, status="passed", changed_base=None,
                      selected_suites=list(selected), suites=suites, modules=modules, retried=[],
                      slowest=[], new_bytecode_caches=[], new_bytecode_files=[], bytecode_scan_error=None)
        report.update(updates)
        self.receipt.write_text(json.dumps(report), encoding="utf-8")
        return report

    def inspect(self, **options):
        inputs = {"progress_file": self.progress, "receipt_file": self.receipt, "now_ns": NOW}
        inputs.update(options)
        result = gate.inspect_gate(**inputs)
        self.assertEqual(set(result), FIELDS)
        return result

    def cli(self, *args):
        finished = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", str(SCRIPT), *map(str, args)],
                                  cwd=self.folder, capture_output=True, check=False, timeout=10)
        self.assertEqual(finished.stderr, b"")
        self.assertEqual(len(finished.stdout.splitlines()), 1)
        result = json.loads(finished.stdout)
        self.assertEqual(set(result), FIELDS)
        return finished.returncode, result

    def test_complete_receipt_overrides_stale_progress(self):
        self.write_receipt()
        self.write_progress(at=NOW - 301 * SECOND)
        result = self.inspect(expect_head=HEAD.upper())
        self.assertEqual(result, dict(status="complete", last_test=TEST_ID, progress_age_s=301,
                                      receipt_status="passed", head=HEAD, dirty=False,
                                      suite_scope=CORE_SCOPE, error=None))

    def fast_desktop_modules(self):
        modules = {}
        for name, cwd, argv in gate.FAST_CORE_COMMANDS["fast_desktop"]:
            argv = list(argv)
            if name == "vitest run":
                argv.append(str(self.folder / "vitest.json"))
            if argv[0] == "python":
                argv[0] = r"C:\Program Files\Python\Python3.14.EXE"
            item = modules[name] = module("core", argv=argv, cwd=cwd)
            item["name"] = name
            if argv[0] in ("npm", "node") and name != "vitest run":
                item["ran"] = item["attempts"][0]["ran"] = 0
        return modules

    def write_fast_desktop_receipt(self, modules):
        self.write_receipt(modules=list(modules.values()), core_lane="fast_desktop", changed_path_count=1,
                           core_pr_base=OTHER_HEAD, core_pr_head=HEAD,
                           core_commands=[{key: item["attempts"][0][key] for key in ("argv", "cwd")}
                                          for item in modules.values()])

    def test_fast_desktop_receipt_validates_command_arguments(self):
        modules = self.fast_desktop_modules()
        self.write_fast_desktop_receipt(modules)
        self.assertEqual(self.inspect()["suite_scope"]["kind"], "fast_core")
        for name, index, value in (
            ("tests/test_oss_privacy_guard.py", 0, "powershell.exe"),
            ("tests/test_oss_privacy_guard.py", 0, r"C:python.exe"),
            ("tests/test_tauri_commercial_invariants.py", 0, r"C:\tools\pythonw.exe"),
            ("tests/test_tauri_commercial_invariants.py", 0, r"\\?\C:\tools\python.exe"),
            ("vitest run", -1, r"C:vitest.json"),
            ("vitest run", -1, r"\\?\C:\temp\vitest.json"),
            ("vitest run", -1, "bad\nfolder/vitest.json"),
            ("vitest run", -1, ""),
        ):
            with self.subTest(name=name, value=value):
                modules = self.fast_desktop_modules()
                modules[name]["attempts"][0]["argv"][index] = value
                self.write_fast_desktop_receipt(modules)
                self.assertEqual(self.inspect()["error"], "invalid_receipt_scope")

    def test_fast_desktop_receipt_requires_tauri_invariants_to_execute(self):
        name = "tests/test_tauri_commercial_invariants.py"
        for ran, skipped in ((0, 0), (1, 1)):
            with self.subTest(ran=ran, skipped=skipped):
                modules = self.fast_desktop_modules()
                item = modules[name]
                for row in (item, item["attempts"][0]):
                    row.update(ran=ran, skipped=skipped)
                self.write_fast_desktop_receipt(modules)
                self.assertEqual(self.inspect()["error"], "invalid_receipt_scope")
        del modules[name]
        self.write_fast_desktop_receipt(modules)
        self.assertEqual(self.inspect()["error"], "invalid_receipt_scope")

    def test_invalid_expected_head_fails_closed(self):
        self.write_receipt()
        for head in (123, HEAD.encode("ascii"), HEAD[:7]):
            with self.subTest(head=head):
                result = self.inspect(expect_head=head)
                self.assertEqual((result["status"], result["error"]),
                                 ("invalid_receipt", "invalid_expected_head"))

    def test_failed_receipt_is_terminal_and_reports_core_timeout_test(self):
        self.write_receipt(status="failed", modules=[
            module("core", "timed_out", last_test=TEST_ID, output="fixture-private-diagnostic")
        ])
        result = self.inspect()
        self.assertEqual((result["status"], result["receipt_status"], result["last_test"]),
                         ("complete", "failed", TEST_ID))
        self.assertNotIn("fixture-private-diagnostic", json.dumps(result))

    def test_passing_status_cannot_coexist_with_matching_nonzero_failure_counts(self):
        item = module("core")
        item["failed"] = item["attempts"][-1]["failed"] = 1
        self.write_receipt(modules=[item])
        code, result = self.cli("--receipt-file", self.receipt)
        self.assertEqual((code, result["status"], result["receipt_status"], result["error"]),
                         (1, "invalid_receipt", None, "invalid_receipt_scope"))

    def test_passing_final_attempt_requires_integer_zero_returncode(self):
        for returncode in (1, -1, False, 0.0, "0", None):
            with self.subTest(returncode=returncode):
                item = module("core")
                item["attempts"][-1]["returncode"] = returncode
                self.write_receipt(modules=[item])
                result = self.inspect()
                self.assertEqual((result["status"], result["receipt_status"], result["error"]),
                                 ("invalid_receipt", None, "invalid_receipt_scope"))

    def test_passing_final_attempt_requires_returncode_field(self):
        item = module("core")
        del item["attempts"][-1]["returncode"]
        self.write_receipt(modules=[item])
        code, result = self.cli("--receipt-file", self.receipt)
        self.assertEqual((code, result["status"], result["receipt_status"], result["error"]),
                         (1, "invalid_receipt", None, "invalid_receipt_scope"))

    def test_passing_final_attempt_can_follow_failed_attempt(self):
        item = module("core")
        item["attempts"].insert(0, module("core", "failed")["attempts"][0])
        self.write_receipt(modules=[item])
        result = self.inspect()
        self.assertEqual((result["status"], result["receipt_status"]), ("complete", "passed"))

    def test_bytecode_drift_and_scan_errors_are_terminal_gate_failures(self):
        evidence = (
            {"new_bytecode_caches": ["fixture-private/__pycache__"]},
            {"new_bytecode_files": ["fixture-private/example.pyc"]},
            {"bytecode_scan_error": "permission denied: fixture-private"},
        )
        for fields in evidence:
            for declared in ("passed", "failed"):
                with self.subTest(fields=fields, declared=declared):
                    self.write_receipt(status=declared, **fields)
                    result = self.inspect()
                    self.assertEqual((result["status"], result["receipt_status"], result["suite_scope"]),
                                     ("complete", "failed", CORE_SCOPE))
                    self.assertNotIn("fixture-private", json.dumps(result))

    def test_rejects_missing_or_malformed_bytecode_evidence(self):
        fields = ("new_bytecode_caches", "new_bytecode_files", "bytecode_scan_error")
        valid = self.write_receipt()
        for field, malformed in zip(fields, ("", [False], False)):
            for missing in (False, True):
                with self.subTest(field=field, missing=missing):
                    row = dict(valid)
                    if missing:
                        del row[field]
                    else:
                        row[field] = malformed
                    self.receipt.write_text(json.dumps(row), encoding="utf-8")
                    result = self.inspect()
                    self.assertEqual((result["status"], result["receipt_status"], result["error"]),
                                     ("invalid_receipt", None, "invalid_receipt_schema"))

    def test_incomplete_receipt_cannot_claim_terminal_status(self):
        self.receipt.write_text(json.dumps({"head": HEAD, "dirty": False, "status": "passed"}), encoding="utf-8")
        result = self.inspect()
        self.assertEqual((result["status"], result["error"], result["suite_scope"]),
                         ("invalid_receipt", "invalid_receipt_scope", None))

    def test_core_full_and_change_filtered_scopes_are_distinct(self):
        self.write_receipt()
        self.assertEqual(self.inspect()["suite_scope"], CORE_SCOPE)
        selected = ("core", "gui", "integration")
        self.write_receipt(selected=selected)
        full = self.inspect()
        self.assertEqual((full["status"], full["suite_scope"]),
                         ("complete", {"kind": "full", "selected_suites": list(selected),
                                       "module_counts": dict.fromkeys(selected, 1), "changed_gui": False}))
        self.write_receipt(selected=selected, modules=[module("core"), module("integration")],
                           changed_base="fixture-private-ref")
        filtered = self.inspect()
        self.assertEqual((filtered["status"], filtered["suite_scope"]),
                         ("complete", {"kind": "partial", "selected_suites": list(selected),
                                       "module_counts": {"core": 1, "gui": 0, "integration": 1}, "changed_gui": True}))
        self.assertNotIn("fixture-private-ref", json.dumps(filtered))

    def test_rejects_inconsistent_suite_metadata(self):
        valid = self.write_receipt()
        malformed = (
            {"selected_suites": []},
            {"selected_suites": ["core", "core"]},
            {"selected_suites": ["unknown"]},
            {"selected_suites": ["core", "integration"]},
            {"selected_suites": ["core", []]},
            {"suites": {"core": {"ran": False, "failed": 0, "skipped": 0}}},
            {"suites": {"core": {"ran": 2, "failed": 0, "skipped": 0}}},
            {"suites": {"core": valid["suites"]["core"], "gui": {}}},
            {"modules": []},
            {"modules": [module("integration")]},
            {"modules": [module("core"), module("core")]},
            {"modules": [dict(module("core"), name="unrecognized")]},
            {"modules": [dict(module("core"), attempts=[])]},
            {"modules": [dict(module("core"), attempts=[{"status": "passed", "ran": 1}])]},
            {"modules": [module("core", "failed")], "suites": {"core": {"ran": 0, "failed": 1, "skipped": 0}}},
            {"changed_base": "ref-without-gui"},
        )
        for fields in malformed:
            with self.subTest(fields=fields):
                self.receipt.write_text(json.dumps(dict(valid, **fields)), encoding="utf-8")
                result = self.inspect()
                self.assertEqual((result["status"], result["error"], result["suite_scope"]),
                                 ("invalid_receipt", "invalid_receipt_scope", None))

    def test_passing_suite_requires_a_test_to_run(self):
        for suite, changed in (("core", None), ("core", "base"), ("gui", None),
                               ("gui", "base"), ("integration", None)):
            with self.subTest(suite=suite, changed=changed):
                item = module(suite)
                item["ran"] = item["attempts"][-1]["ran"] = 0
                selected = (suite, "gui") if changed and suite != "gui" else (suite,)
                self.write_receipt(selected=selected, modules=[item], changed_base=changed)
                result = self.inspect()
                self.assertEqual((result["status"], result["error"]),
                                 ("invalid_receipt", "invalid_receipt_scope"))

    def test_gui_count_is_checked_across_the_suite(self):
        empty = module("gui")
        empty["name"] = "tests/gui/test_empty.py"
        empty["ran"] = empty["attempts"][-1]["ran"] = 0
        self.write_receipt(selected=("gui",), modules=[empty, module("gui")])
        self.assertEqual(self.inspect()["receipt_status"], "passed")

    def test_unfiltered_gui_requires_modules_but_a_changed_slice_may_be_empty(self):
        self.write_receipt(selected=("gui",), modules=[])
        self.assertEqual(self.inspect()["error"], "invalid_receipt_scope")
        self.write_receipt(selected=("gui",), modules=[], changed_base="base")
        self.assertEqual(self.inspect()["suite_scope"],
                         {"kind": "partial", "selected_suites": ["gui"], "module_counts": {"gui": 0},
                          "changed_gui": True})

    def test_large_failure_output_is_terminal_and_stays_private(self):
        self.write_receipt(status="failed", modules=[
            module("core", "failed", output="fixture-private-diagnostic " + "x" * (2 * 1024 * 1024))
        ])
        self.assertGreater(self.receipt.stat().st_size, 1024 * 1024)
        result = self.inspect()
        self.assertEqual((result["status"], result["receipt_status"], result["suite_scope"]),
                         ("complete", "failed", CORE_SCOPE))
        self.assertNotIn("fixture-private-diagnostic", json.dumps(result))

    def test_discovery_failure_id_survives_in_progress_and_timeout_receipts(self):
        self.write_progress(f"{DISCOVERY_ERROR_ID}\n".encode("ascii"))
        self.assertEqual(self.inspect()["last_test"], DISCOVERY_ERROR_ID)
        self.write_receipt(status="failed", modules=[
            module("core", "timed_out", last_test=DISCOVERY_ERROR_ID)
        ])
        self.assertEqual(self.inspect(progress_file=None)["last_test"], DISCOVERY_ERROR_ID)

    def test_no_receipt_with_fresh_progress_is_running(self):
        self.write_progress()
        result = self.inspect(expect_head=HEAD)
        self.assertEqual((result["status"], result["last_test"], result["progress_age_s"], result["head"]),
                         ("running", TEST_ID, 1, None))

    def test_staleness_threshold_is_inclusive(self):
        self.write_progress(at=NOW - 300 * SECOND)
        self.assertEqual(self.inspect()["status"], "stalled")
        self.assertEqual(self.inspect(max_stale_s=300.001)["status"], "running")

    def test_neither_input_exists(self):
        result = self.inspect()
        self.assertEqual((result["status"], result["error"], result["last_test"]),
                         ("missing_receipt", "receipt_missing", None))

    def test_empty_or_unterminated_only_does_not_show_progress(self):
        for data in (b"", TEST_ID.encode("ascii"), b"\r\n"):
            with self.subTest(data=data):
                self.write_progress(data)
                result = self.inspect()
                self.assertEqual((result["status"], result["error"], result["last_test"]),
                                 ("missing_receipt", "no_complete_progress", None))

    def test_ignores_partial_unrelated_and_non_utf8_lines(self):
        self.write_progress(f"{TEST_ID}\r\n".encode("ascii") +
                            b"C:/fixture-private-path\n\xff\n"
                            b"test_sample.TestChecks.test_unterminated")
        result = self.inspect()
        self.assertEqual(result["last_test"], TEST_ID)
        self.assertNotIn("fixture-private-path", json.dumps(result))

    def test_tail_discards_midline_fragment_but_keeps_exact_boundary(self):
        line = f"{TEST_ID}\n".encode("ascii")
        for prefix, last_test in ((b"junk\n", TEST_ID), (b"junkX", None)):
            with self.subTest(prefix=prefix), patch.object(gate, "MAX_PROGRESS_TAIL_BYTES", len(line)):
                self.write_progress(prefix + line)
                self.assertEqual(self.inspect()["last_test"], last_test)

    def test_verifier_console_progress_shapes(self):
        self.write_progress(b"START core unittest discovery attempt=1\n"
                            b"FINISH integration tests/test_integration.py attempt=1 status=timed_out "
                            b"seconds=5.000 ran=0 failed=1 skipped=0\n"
                            b"START gui tests/gui/test_picker.py attempt=2")
        self.assertEqual(self.inspect()["last_test"], "test_integration")
        self.write_progress(b"START gui tests\\gui\\test_picker.py attempt=2\n")
        self.assertEqual(self.inspect()["last_test"], "test_picker")
        self.write_progress(b"START core unittest discovery attempt=1\n")
        self.assertEqual(self.inspect()["last_test"], "unittest discovery")

    def test_complete_progress_lines_in_utf16le_and_utf8(self):
        start = "START gui tests/gui/test_picker.py attempt=2"
        finish = ("FINISH integration tests/test_integration.py attempt=1 status=timed_out "
                  "seconds=5.000 ran=0 failed=1 skipped=0")
        for encoding, prefix in (("utf-8", ""), ("utf-16-le", "\ufeff")):
            log = prefix
            for line, expected in ((start, "test_picker"), (TEST_ID, TEST_ID),
                                   (finish, "test_integration")):
                with self.subTest(encoding=encoding, expected=expected):
                    log += line + "\r\n"
                    self.write_progress((log + "caf\u00e9 \U0001f680\r\n" + TEST_ID).encode(encoding))
                    result = self.inspect()
                    self.assertEqual((result["status"], result["last_test"], result["error"]),
                                     ("running", expected, None))

    def test_utf16le_tail_aligns_odd_and_even_offsets(self):
        limit = gate.MAX_PROGRESS_TAIL_BYTES
        # Put the marker at the tail boundary, followed by unrelated output.
        line = TEST_ID + "\r\n"
        tail = (line + "x" * (limit // 2 - len(line) - 1) + "\n").encode("utf-16-le")
        for boundary, marker in (("\n", TEST_ID), ("x", None)):
            prefix = ("\ufeff" + "older\n" * 6000 + boundary).encode("utf-16-le")
            for partial in (b"", b"\n"):
                with self.subTest(boundary=boundary, odd=bool(partial)):
                    self.write_progress(prefix + tail + partial)
                    self.assertEqual(self.inspect()["last_test"], marker)

    def test_progress_first_line_after_bom_is_complete(self):
        for encoding in ("utf-8", "utf-16-le"):
            bom = "\ufeff".encode(encoding)
            line = bom + f"{TEST_ID}\r\n".encode(encoding)
            self.write_progress(line)
            for limit in (len(line), len(line) - 1, len(line) - len(bom)):
                with self.subTest(encoding=encoding, limit=limit):
                    with patch.object(gate, "MAX_PROGRESS_TAIL_BYTES", limit):
                        result = self.inspect()
                    self.assertEqual((result["status"], result["last_test"]), ("running", TEST_ID))

    def test_utf16le_partial_newline_does_not_complete_a_marker(self):
        complete = ("\ufeff" + TEST_ID + "\n").encode("utf-16-le")
        unfinished = "test_sample.TestChecks.test_later".encode("utf-16-le") + b"\n"
        self.write_progress(complete + unfinished)
        self.assertEqual(self.inspect()["last_test"], TEST_ID)

    def test_future_and_negative_mtime_are_invalid(self):
        self.write_progress(at=NOW + SECOND)
        self.assertEqual(self.inspect()["error"], "invalid_progress_mtime")
        with patch.object(gate, "_read_file", return_value=(b"", -1, False)):
            self.assertEqual(self.inspect(receipt_file=None)["error"], "invalid_progress_mtime")

    def test_invalid_json_cases_are_bounded_and_win_over_progress(self):
        self.write_progress()
        for data in (b"", b"{", b"\xff", b'{"unknown":NaN}', b'{"unknown":Infinity}',
                     b'{"unknown":-Infinity}', b'{"unknown":1e999}',
                     b'{"head":"first","head":"second"}', b"[" * 10000 + b"]" * 9999):
            with self.subTest(data=data[:30]):
                self.receipt.write_bytes(data)
                result = self.inspect()
                self.assertEqual((result["status"], result["error"], result["last_test"]),
                                 ("invalid_receipt", "invalid_receipt_json", TEST_ID))

    def test_oversized_receipt(self):
        with self.receipt.open("wb") as stream:
            stream.truncate(gate.MAX_RECEIPT_BYTES + 1)
        result = self.inspect()
        self.assertEqual((result["status"], result["error"]), ("invalid_receipt", "receipt_too_large"))

    def test_invalid_receipt_schema(self):
        for fields in ({"dirty": 1}, {"head": "not-a-sha"}, {"status": "running"}, {"status": None}):
            with self.subTest(fields=fields):
                self.write_receipt(**fields)
                self.assertEqual(self.inspect()["error"], "invalid_receipt_schema")

    def test_head_mismatch_precedes_dirty_status(self):
        self.write_receipt(dirty=True)
        result = self.inspect(expect_head=OTHER_HEAD)
        self.assertEqual((result["status"], result["error"], result["head"], result["dirty"]),
                         ("head_mismatch", "unexpected_head", HEAD, True))

    def test_dirty_matching_receipt_is_invalid(self):
        self.write_receipt(dirty=True)
        self.assertEqual(self.inspect(expect_head=HEAD)["error"], "dirty_receipt")

    def test_directories_and_symlink_metadata_are_unsafe(self):
        self.receipt.mkdir()
        result = self.inspect()
        self.assertEqual((result["status"], result["error"]), ("invalid_receipt", "unsafe_file"))
        symlink_info = type("LinkStat", (), {"st_mode": gate.stat.S_IFLNK})()
        reparse_info = type("ReparseStat", (), {"st_mode": gate.stat.S_IFREG,
                                               "st_file_attributes": gate.stat.FILE_ATTRIBUTE_REPARSE_POINT})()
        for info in (symlink_info, reparse_info):
            real_lstat = Path.lstat
            with patch.object(Path, "lstat", lambda path: info if path == self.receipt else real_lstat(path)):
                with patch.object(gate.os, "open") as opened:
                    self.assertEqual(self.inspect(progress_file=None)["error"], "unsafe_file")
                    opened.assert_not_called()

    def test_real_symlink_parent_is_rejected_for_receipt_and_progress(self):
        target = self.folder / "real"
        target.mkdir()
        self.receipt = target / self.receipt.name
        self.progress = target / self.progress.name
        self.write_receipt()
        self.write_progress()
        link = self.folder / "redirect"
        try:
            link.symlink_to(target, target_is_directory=True)
        except NotImplementedError:
            self.skipTest("directory symlinks unavailable in this environment")
        except OSError as error:
            if error.errno in (errno.EACCES, errno.EPERM, errno.ENOSYS, errno.EOPNOTSUPP):
                self.skipTest("directory symlinks unavailable in this environment")
            if getattr(error, "winerror", None) in (50, 1314):
                self.skipTest("directory symlinks unavailable in this environment")
            raise

        for options in ({"receipt_file": link / self.receipt.name, "progress_file": None},
                        {"progress_file": link / self.progress.name, "receipt_file": None},
                        {"receipt_file": link / ".." / "redirect" / self.receipt.name, "progress_file": None}):
            with self.subTest(options=options), patch.object(gate.os, "open") as opened:
                self.assertEqual(self.inspect(**options)["error"], "unsafe_file")
                opened.assert_not_called()

    def test_mocked_symlink_and_reparse_ancestors_are_rejected_before_opening(self):
        self.write_receipt()
        subfolder = self.folder / "existing"
        subfolder.mkdir()
        nested_receipt = subfolder / self.receipt.name
        nested_receipt.write_bytes(self.receipt.read_bytes())
        nested_progress = subfolder / self.progress.name
        nested_progress.write_bytes(f"{TEST_ID}\n".encode("ascii"))
        real_lstat = Path.lstat
        for info in (SimpleNamespace(st_mode=gate.stat.S_IFLNK),
                     SimpleNamespace(st_mode=gate.stat.S_IFDIR,
                                     st_file_attributes=gate.stat.FILE_ATTRIBUTE_REPARSE_POINT)):
            for target in (self.folder, subfolder):
                with self.subTest(info=info, target=target):
                    def lstat(path):
                        return info if path == target else real_lstat(path)

                    with patch.object(Path, "lstat", lstat), patch.object(gate.os, "open") as opened:
                        for options in ({"receipt_file": nested_receipt, "progress_file": None},
                                        {"progress_file": nested_progress, "receipt_file": None}):
                            self.assertEqual(self.inspect(**options)["error"], "unsafe_file")
                        opened.assert_not_called()

    def test_unreadable_input_does_not_serialize_error_or_path(self):
        with patch.object(Path, "lstat", side_effect=PermissionError("fixture-private-path")):
            result = self.inspect(progress_file=None)
        self.assertEqual(result["error"], "receipt_unreadable")
        self.assertNotIn("fixture-private-path", json.dumps(result))

    def test_cli_exit_codes_include_invalid_arguments(self):
        receipt_option = ("--receipt-file", self.receipt)
        cases = ((receipt_option, 1, "missing_receipt"), ((), 2, "invalid_receipt"),
                 (("--unknown-private-argument",), 2, "invalid_receipt"))
        for argv, exit_code, status in cases:
            with self.subTest(argv=argv):
                code, result = self.cli(*argv)
                self.assertEqual((code, result["status"]), (exit_code, status))
        for threshold in ("nan", "inf", "-inf", "0", "-5"):
            with self.subTest(threshold=threshold):
                code, result = self.cli(*receipt_option, f"--max-stale-s={threshold}")
                self.assertEqual((code, result["error"]), (2, "invalid_cli_args"))
        code, result = self.cli(*receipt_option, "--expect-head", "abc")
        self.assertEqual((code, result["error"]), (2, "invalid_cli_args"))

    def test_receipt_and_progress_paths_reject_controls_and_parent_components(self):
        self.write_receipt()
        for path in ("folder/../receipt.json", r"folder\..\receipt.json", r"C:receipt.json",
                     "receipt.json:stream", "receipt\x00.json", "receipt\x1b.json"):
            with self.subTest(path=path), patch.object(Path, "lstat", side_effect=AssertionError("unsafe read")):
                self.assertEqual(self.inspect(receipt_file=path, progress_file=None)["error"], "unsafe_file")
                self.assertEqual(self.inspect(receipt_file=None, progress_file=path)["error"], "unsafe_file")
        for options in (("--receipt-file", "folder/../receipt.json"),
                        ("--progress-file", r"folder\..\progress.log"),
                        ("--receipt-file", self.receipt, "--max-stale-s", "1_000")):
            with self.subTest(options=options):
                code, result = self.cli(*options)
                self.assertEqual((code, result["error"]), (2, "invalid_cli_args"))

    def test_receipt_checks_nonfinal_attempt_fields_and_path_lists(self):
        for fields in ({"ran": True}, {"returncode": False}, {"seconds": True}, {"seconds": -1},
                       {"skipped": 11}):
            with self.subTest(fields=fields):
                item = module("core")
                prior = dict(item["attempts"][0], status="timed_out")
                prior.update(fields)
                item["attempts"].insert(0, prior)
                self.write_receipt(modules=[item])
                self.assertEqual(self.inspect()["error"], "invalid_receipt_scope")
        for fields in ({"new_bytecode_files": ["../outside.pyc"]},
                       {"bytecode_scan_error": "spoof\nerror"}):
            with self.subTest(fields=fields):
                self.write_receipt(**fields)
                self.assertEqual(self.inspect()["error"], "invalid_receipt_schema")

    def test_cli_help_explains_exit_zero_and_failed_receipts(self):
        result = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", str(SCRIPT), "--help"],
                                cwd=self.folder, capture_output=True, check=False, timeout=10)
        self.assertEqual(result.returncode, 0)
        self.assertEqual(result.stderr, b"")
        help_text = b" ".join(result.stdout.split())
        self.assertIn(b"Exit 0 means running or complete.", help_text)
        self.assertIn(b'receipt_status is "passed" or "failed". Inspect receipt_status', help_text)

    def test_cli_success_failure_and_zero_writes(self):
        self.write_progress(at=time.time_ns() - 10 * SECOND)
        self.write_receipt(status="failed")
        def snapshot():
            return {path.name: (path.stat().st_mtime_ns, path.read_bytes())
                    for path in self.folder.iterdir()}
        before = snapshot()
        for argv, code, status in (
            (("--receipt-file", self.receipt), 0, "complete"),
            (("--receipt-file", self.receipt, "--expect-head", OTHER_HEAD), 1, "head_mismatch"),
            (("--progress-file", self.progress), 0, "running"),
            (("--progress-file", self.progress, "--max-stale-s", "1"), 1, "stalled"),
        ):
            with self.subTest(status=status):
                exit_code, result = self.cli(*argv)
                self.assertEqual((exit_code, result["status"]), (code, status))
        self.assertEqual(snapshot(), before)


REPO = "Owner/fleet-watch"
PR_HEAD = "d" * 40
BASE = "c" * 40
BOUND_FIELDS = {"ok", "provenance", "reason", "identity", "suite_totals", "suite_scope"}


class BoundReceiptTests(unittest.TestCase):
    """A sidecar binds a receipt to one PR head, base, tested merge, slot, scope and receipt content digest."""

    write_receipt = GateReceiptTests.write_receipt

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name).resolve()
        self.receipt = self.folder / "pr7-aaaaaaa-core-20261123.json"
        self.sidecar = self.folder / (self.receipt.name + gate.SIDECAR_SUFFIX)

    def write_sidecar(self, *, suite="core", slot="core", legacy=False, **overrides):
        inspected = gate.inspect_gate(receipt_file=self.receipt, include_digest=not legacy)
        doc = inspected if legacy else gate.build_sidecar(
            inspected, repo=REPO, pr=7, pr_head=PR_HEAD.upper(), tested_base=BASE, tested_merge=HEAD,
            slot=slot, suite=suite)
        doc.update(overrides)
        self.sidecar.write_text(json.dumps(doc), encoding="utf-8")
        return doc

    def check(self, **options):
        result = gate.check_bound_receipt(self.receipt, **options)
        self.assertEqual(set(result), BOUND_FIELDS)
        return result

    def expect(self, **overrides):
        expected = dict(expect_repo=REPO, expect_pr=7, expect_head=PR_HEAD, expect_base=BASE, expect_slot="core")
        expected.update(overrides)
        return expected

    def test_sidecar_keeps_legacy_fields_and_adds_the_identity(self):
        self.write_receipt()
        doc = self.write_sidecar()
        legacy = gate.inspect_gate(receipt_file=self.receipt)
        self.assertEqual({key: doc[key] for key in legacy}, legacy)
        self.assertEqual(doc["schema_version"], gate.SIDECAR_SCHEMA_VERSION)
        self.assertEqual((doc["repo"], doc["pr"], doc["pr_head"], doc["tested_base"], doc["tested_merge"], doc["slot"]),
                         (REPO, 7, PR_HEAD, BASE, HEAD, "core"))
        self.assertEqual(doc["required_suite_scope"], {"suites": ["core"], "complete": True})
        self.assertEqual(doc["receipt_sha256"], gate.receipt_digest(self.receipt.read_bytes()))
        self.assertNotIn("receipt_sha256", gate.inspect_gate(receipt_file=self.receipt))

    def test_a_core_only_receipt_satisfies_the_core_slot_exactly(self):
        self.write_receipt()
        self.write_sidecar()
        for label, options in (("full", self.expect()),
                               ("prefix and case", self.expect(expect_repo=REPO.lower(), expect_head=PR_HEAD[:7].upper(),
                                                               expect_base=BASE[:12])),
                               ("nothing expected", {})):
            with self.subTest(label):
                result = self.check(**options)
                self.assertEqual((result["ok"], result["provenance"], result["reason"]), (True, "bound", None))
                self.assertEqual(result["identity"]["tested_merge"], HEAD)
                self.assertEqual(result["suite_totals"], {"core": {"ran": 1, "failed": 0, "skipped": 0}})

    def test_moved_head_or_base_and_other_identities_are_refused(self):
        self.write_receipt()
        self.write_sidecar()
        for options, reason in ((self.expect(expect_head=OTHER_HEAD), "head_moved"),
                                (self.expect(expect_head=OTHER_HEAD[:7]), "head_moved"),
                                (self.expect(expect_head=PR_HEAD[:-1] + "e"), "head_moved"),
                                (self.expect(expect_base=OTHER_HEAD), "base_moved"),
                                (self.expect(expect_base=BASE[:8] + "0"), "base_moved"),
                                (self.expect(expect_pr=8), "pr_mismatch"),
                                (self.expect(expect_repo="Owner/other"), "repo_mismatch"),
                                (self.expect(expect_slot="gui"), "slot_mismatch"),
                                (self.expect(expect_merge=OTHER_HEAD), "merge_moved"),
                                (self.expect(expect_merge=HEAD[:7] + "0"), "merge_moved")):
            with self.subTest(reason=reason, options=options):
                result = self.check(**options)
                self.assertEqual((result["ok"], result["provenance"], result["reason"]), (False, "bound", reason))

    def test_bound_inputs_refuse_malformed_expectations_even_for_legacy_receipts(self):
        self.write_receipt()
        self.write_sidecar(legacy=True)
        for options in ({"expect_pr": True}, {"expect_pr": -1}, {"expect_pr": "7"},
                        {"expect_repo": "Owner/../other"}, {"expect_slot": "core\x1b"},
                        {"expect_head": PR_HEAD[:6]}, {"expect_merge": "a" * 65}, {"require_bound": 1}):
            with self.subTest(options=options):
                self.assertEqual(self.check(**options)["reason"], "invalid_expectations")
        self.assertEqual(self.check(binding={"accept_legacy": "false"})["reason"], "invalid_binding")
        self.assertEqual(self.check(sidecar_file="../outside.json")["reason"], "unsafe_file")

    def test_bound_sidecar_rejects_control_characters_and_noninteger_prs(self):
        self.write_receipt()
        for overrides in ({"repo": "Owner/../other"}, {"slot": "core\x1b"}, {"pr": 7.0}, {"pr": True},
                          {"pr": -1}, {"schema_version": True}):
            with self.subTest(overrides=overrides):
                self.write_sidecar(**overrides)
                self.assertEqual(self.check()["reason"], "invalid_sidecar")

    def test_a_copied_receipt_keeps_the_identity_it_was_gated_for(self):
        self.write_receipt()
        self.write_sidecar()
        copy = self.folder / "pr8-aaaaaaa-core-20261123.json"
        copy.write_bytes(self.receipt.read_bytes())
        copy.with_name(copy.name + gate.SIDECAR_SUFFIX).write_bytes(self.sidecar.read_bytes())
        result = gate.check_bound_receipt(copy, **self.expect(expect_pr=8))
        self.assertEqual((result["ok"], result["reason"]), (False, "pr_mismatch"))

    def test_receipt_content_and_digest_tampering_are_refused(self):
        self.write_receipt()
        self.write_sidecar()
        original = self.receipt.read_bytes()
        self.receipt.write_bytes(original + b"\n")  # same verdict, different bytes
        self.assertEqual(self.check(**self.expect())["reason"], "receipt_digest_mismatch")
        self.receipt.write_bytes(original)
        self.write_sidecar(receipt_sha256="0" * 64)
        self.assertEqual(self.check(**self.expect())["reason"], "receipt_digest_mismatch")
        for digest in ("0" * 63, "G" * 64, None, 5):
            with self.subTest(digest=digest):
                self.write_sidecar(receipt_sha256=digest)
                self.assertEqual(self.check()["reason"], "invalid_sidecar")

    def test_the_tested_merge_must_be_the_receipt_head(self):
        self.write_receipt()
        self.write_sidecar(tested_merge=OTHER_HEAD)
        self.assertEqual(self.check()["reason"], "merge_mismatch")
        self.write_sidecar(head=OTHER_HEAD)  # the legacy verdict field disagrees with the receipt
        self.assertEqual(self.check()["reason"], "sidecar_mismatch")

    def test_wrong_focused_and_zero_test_scopes_are_refused(self):
        gui = dict(module("gui"), name="tests/gui/test_sample.py")
        cases = (
            ("core receipt for the GUI slot", dict(selected=("core",)), dict(suite="gui", slot="gui"), "wrong_scope"),
            ("focused GUI run for full GUI", dict(selected=("core", "gui"), changed_base="main",
                                                  modules=[module("core"), gui]),
             dict(suite="gui", slot="gui"), "focused_scope"),
            ("empty focused GUI run", dict(selected=("gui",), changed_base="main", modules=[]),
             dict(suite="gui", slot="gui", required_suite_scope={"suites": ["gui"], "complete": False}),
             "zero_tests"),
        )
        for label, receipt, sidecar, reason in cases:
            with self.subTest(label):
                self.write_receipt(**receipt)
                self.write_sidecar(**sidecar)
                result = self.check()
                self.assertEqual((result["ok"], result["provenance"], result["reason"]), (False, "bound", reason))

    def skipping(self, suite, ran, skipped):
        row = module(suite)
        row.update(ran=ran, skipped=skipped)
        row["attempts"][0].update(ran=ran, skipped=skipped)
        return row

    def test_an_all_skipped_suite_earns_no_bound_pass_but_a_mixed_one_does(self):
        for label, row, reason in (("all skipped", self.skipping("core", 3, 3), "zero_tests"),
                                   ("mixed pass and skip", self.skipping("core", 3, 2), None)):
            with self.subTest(label):
                self.write_receipt(modules=[row])
                self.write_sidecar()
                result = self.check(**self.expect())
                self.assertEqual((result["ok"], result["reason"]), (reason is None, reason))

    def test_full_core_with_a_focused_gui_run_still_satisfies_core(self):
        gui = dict(module("gui"), name="tests/gui/test_sample.py")
        self.write_receipt(selected=("core", "gui"), changed_base="main", modules=[module("core"), gui])
        self.write_sidecar()
        result = self.check(slots={"core": "core", "gui": "gui"}, **self.expect())
        self.assertEqual((result["ok"], result["reason"]), (True, None))
        self.write_sidecar(suite="gui", slot="gui")
        result = self.check(slots={"core": "core", "gui": "gui"}, **self.expect(expect_slot="gui"))
        self.assertEqual((result["ok"], result["reason"]), (False, "focused_scope"))

    def test_the_trusted_slot_mapping_overrides_a_self_declared_scope(self):
        slots = {"core": "core", "gui": "gui"}
        self.write_receipt()  # a CORE-only receipt
        for label, sidecar, options, reason in (
            ("matches the slot", {}, {}, None),
            ("gui slot claiming a core scope", dict(slot="gui"), {}, "scope_mismatch"),
            ("gui slot, gui scope, core receipt", dict(slot="gui", suite="gui"), {}, "wrong_scope"),
            ("slot the config does not know", dict(slot="nightly"), {}, "unknown_slot"),
            ("malformed mapping", {}, dict(slots={"core": "unit"}), "unknown_slot"),
            ("expected the gui slot", {}, dict(expect_slot="gui"), "slot_mismatch"),
        ):
            with self.subTest(label):
                self.write_sidecar(**sidecar)
                result = self.check(**dict(dict(slots=slots, **self.expect(expect_slot=None)), **options))
                self.assertEqual((result["ok"], result["reason"]), (reason is None, reason))
        self.write_sidecar(slot="gui")
        self.assertTrue(self.check()["ok"], "without a mapping the declared scope still decides (callers opt in)")

    def test_scope_problem_accepts_wider_receipts_and_names_each_shortfall(self):
        core = {"core": {"ran": 3, "failed": 0, "skipped": 0}}
        everything = dict(core, gui={"ran": 2, "failed": 0, "skipped": 0},
                          integration={"ran": 1, "failed": 0, "skipped": 0})
        full_scope = {"kind": "full", "selected_suites": list(gate.SUITES), "changed_gui": False}
        need_core = gate.required_suite_scope("core")
        self.assertIsNone(gate.scope_problem(CORE_SCOPE, core, need_core))
        self.assertIsNone(gate.scope_problem(full_scope, everything, need_core))
        self.assertEqual(gate.scope_problem(CORE_SCOPE, core, gate.required_suite_scope("gui")), "wrong_scope")
        self.assertEqual(gate.scope_problem(CORE_SCOPE, {}, need_core), "wrong_scope")
        self.assertEqual(gate.scope_problem(None, None, need_core), "wrong_scope")
        # The --changed filter narrows GUI only: it vetoes a complete GUI requirement, never a CORE one.
        focused = dict(full_scope, kind="partial", changed_gui=True)
        self.assertIsNone(gate.scope_problem(focused, everything, need_core))
        self.assertEqual(gate.scope_problem(focused, everything, gate.required_suite_scope("gui")), "focused_scope")
        self.assertEqual(gate.scope_problem(dict(full_scope, changed_gui=None), everything,
                                            gate.required_suite_scope("gui")), "focused_scope")
        self.assertEqual(gate.scope_problem(CORE_SCOPE, {"core": dict(core["core"], skipped=3)}, need_core),
                         "zero_tests")
        self.assertIsNone(gate.scope_problem(CORE_SCOPE, {"core": dict(core["core"], skipped=2)}, need_core))
        self.assertEqual(gate.scope_problem(CORE_SCOPE, {"core": dict(core["core"], failed=1)}, need_core),
                         "failed_tests")
        self.assertEqual(gate.scope_problem(CORE_SCOPE, {"core": dict(core["core"], ran=0)}, need_core), "zero_tests")
        for required in (None, {}, {"suites": [], "complete": True}, {"suites": ["unit"], "complete": True},
                         {"suites": ["core", "core"], "complete": True}, {"suites": ["core"], "complete": 1}):
            with self.subTest(required=required):
                self.assertEqual(gate.scope_problem(CORE_SCOPE, core, required), "invalid_required_scope")

    def test_scope_problem_fails_closed_on_malformed_scope_and_totals(self):
        core = {"core": {"ran": 3, "failed": 0, "skipped": 0}}
        need_core = gate.required_suite_scope("core")
        # A string selection must not satisfy a requirement through substring matching.
        self.assertEqual(gate.scope_problem(dict(CORE_SCOPE, selected_suites="core"), core, need_core), "wrong_scope")
        for counts in (None, [], {}, {"ran": 3, "failed": 0}, {"ran": "3", "failed": 0, "skipped": 0},
                       {"ran": 3, "failed": True, "skipped": 0}, {"ran": -1, "failed": 0, "skipped": 0}):
            with self.subTest(counts=counts):
                self.assertEqual(gate.scope_problem(CORE_SCOPE, {"core": counts}, need_core), "invalid_receipt_scope")

    def test_sha_matches_refuses_non_string_inputs(self):
        self.assertTrue(gate.sha_matches(HEAD, HEAD[:7]))
        for full, expected in ((HEAD, None), (HEAD, 7), (None, HEAD), (HEAD, [HEAD])):
            with self.subTest(full=full, expected=expected):
                self.assertFalse(gate.sha_matches(full, expected))

    def test_passed_scenarios_reads_the_validated_receipt(self):
        gui = module("gui")
        self.write_receipt(selected=("core", "gui"), modules=[module("core"), gui])
        self.assertEqual(gate.passed_scenarios(self.receipt.read_bytes()),
                         ["core", "gui", "tests/gui/test_sample.py", "unittest discovery"])
        skipped = dict(module("core"), skipped=1)
        skipped["attempts"][-1]["skipped"] = 1
        self.write_receipt(modules=[skipped])
        self.assertEqual(gate.passed_scenarios(self.receipt.read_bytes()), [])
        self.write_receipt(dirty=True)
        self.assertEqual(gate.passed_scenarios(self.receipt.read_bytes()), [])
        self.write_receipt(status="failed", modules=[module("core", "failed")])
        self.assertEqual(gate.passed_scenarios(self.receipt.read_bytes()), [])

    def test_passed_scenarios_raises_input_error_for_malformed_receipts(self):
        report = self.write_receipt()
        valid = json.dumps(report)
        bad_modules = ("not a list", [None], [dict(module("core"), name=None)], [dict(module("core"), name=7)],
                       [{k: v for k, v in module("core").items() if k != "name"}],
                       [{k: v for k, v in module("core").items() if k != "status"}],
                       [dict(module("core"), status="skipped")], [dict(module("core"), failed="0")],
                       [{k: v for k, v in module("core").items() if k != "failed"}],
                       [dict(module("core"), failed=None)])
        cases = [json.dumps(dict(report, modules=bad)).encode() for bad in bad_modules]
        cases += [
            json.dumps({k: v for k, v in report.items() if k != "modules"}).encode(),
            valid.replace('"modules": [', '"modules": [], "modules": [', 1).encode(),  # duplicate key
            valid.replace('"seconds": 1.25', '"seconds": NaN', 1).encode(),
            valid.replace('"seconds": 1.25', '"seconds": 1e999', 1).encode(),
            b"\xff" + valid.encode(), b"[]", b"",
        ]
        for data in cases:
            with self.subTest(data=data[:120]):
                with self.assertRaises(gate.InputError):
                    gate.passed_scenarios(data)

    def test_legacy_sidecars_stay_readable_with_limited_provenance(self):
        self.write_receipt()
        self.write_sidecar(legacy=True)
        legacy_on = {"accept_legacy": True}
        result = self.check(binding=legacy_on, corroborated=True,
                            **self.expect(expect_pr=99, expect_head=OTHER_HEAD, expect_merge=HEAD[:7]))
        self.assertEqual((result["ok"], result["provenance"], result["reason"], result["identity"]),
                         (True, "legacy", None, None))
        result = self.check(binding={"accept_legacy": False}, corroborated=True, expect_merge=HEAD)
        self.assertEqual((result["ok"], result["provenance"], result["reason"]), (False, "legacy", "legacy_sidecar"))
        self.write_sidecar(legacy=True, receipt_status="failed")
        self.assertEqual(self.check()["reason"], "sidecar_mismatch")

    def test_legacy_is_off_by_default_and_needs_a_corroborating_run_record(self):
        self.assertIs(gate.BINDING_DEFAULTS["accept_legacy"], False)
        self.write_receipt()
        self.write_sidecar(legacy=True)
        result = self.check(corroborated=True, expect_merge=HEAD)
        self.assertEqual((result["ok"], result["provenance"], result["reason"]), (False, "legacy", "legacy_sidecar"))
        legacy_on = {"accept_legacy": True}
        for label, options, reason in (
                ("no run record", {}, "legacy_uncorroborated"),
                ("no run record, merge given", {"expect_merge": HEAD}, "legacy_uncorroborated"),
                ("record without a merge", {"corroborated": True}, "legacy_uncorroborated"),
                ("record names another merge", {"corroborated": True, "expect_merge": OTHER_HEAD}, "merge_moved"),
                ("record names this merge", {"corroborated": True, "expect_merge": HEAD}, None)):
            with self.subTest(label):
                result = self.check(binding=legacy_on, **options)
                self.assertEqual((result["ok"], result["reason"]), (reason is None, reason))
                self.assertEqual(result["provenance"], "legacy")
        self.assertEqual(self.check(binding=legacy_on, corroborated="yes", expect_merge=HEAD)["reason"],
                         "invalid_expectations")

    def test_binding_off_still_holds_a_legacy_sidecar_to_the_expected_merge(self):
        self.write_receipt()
        self.write_sidecar(legacy=True)
        off = {"enabled": False}
        self.assertTrue(self.check(binding=off)["ok"], "the off switch keeps legacy reads without a run record")
        self.assertTrue(self.check(binding=off, expect_merge=HEAD[:7])["ok"])
        result = self.check(binding=off, expect_merge=OTHER_HEAD)
        self.assertEqual((result["ok"], result["provenance"], result["reason"]), (False, "legacy", "merge_moved"))

    def test_require_bound_refuses_a_legacy_or_missing_sidecar(self):
        self.write_receipt()
        self.assertEqual(self.check(require_bound=True)["reason"], "sidecar_missing")
        self.write_sidecar(legacy=True)
        result = self.check(require_bound=True)
        self.assertEqual((result["ok"], result["provenance"], result["reason"]), (False, "legacy", "legacy_sidecar"))
        self.assertTrue(self.check(require_bound=True, binding={"enabled": False})["ok"], "binding off")
        self.write_sidecar()
        self.assertTrue(self.check(require_bound=True, **self.expect(expect_merge=HEAD[:7]))["ok"])

    def test_an_unversioned_sidecar_with_binding_fields_is_not_legacy(self):
        self.write_receipt()
        bound = self.write_sidecar()
        for key in gate.IDENTITY_KEYS[1:]:
            with self.subTest(key=key):
                legacy = gate.inspect_gate(receipt_file=self.receipt)
                self.sidecar.write_text(json.dumps(dict(legacy, **{key: bound[key]})), encoding="utf-8")
                result = self.check(**self.expect())
                self.assertEqual((result["ok"], result["reason"]), (False, "invalid_sidecar"))
        doc = dict(bound)
        del doc["schema_version"]  # a version-stripped bound sidecar must not downgrade to legacy
        self.sidecar.write_text(json.dumps(doc), encoding="utf-8")
        self.assertEqual(self.check(**self.expect(expect_pr=99))["reason"], "invalid_sidecar")
        self.assertTrue(self.check(binding={"enabled": False})["ok"], "binding off reads it as legacy")

    def test_binding_off_reads_every_sidecar_as_legacy(self):
        self.write_receipt()
        self.write_sidecar(pr=8, receipt_sha256="0" * 64)
        off = {"enabled": False, "accept_legacy": False}
        result = self.check(binding=off, **self.expect())
        self.assertEqual((result["ok"], result["provenance"], result["identity"]), (True, "legacy", None))
        self.assertEqual(self.check(**self.expect())["reason"], "receipt_digest_mismatch")

    def test_receipt_and_sidecar_failures_are_named(self):
        self.assertEqual(self.check()["reason"], "receipt_missing")
        self.write_receipt(dirty=True)
        self.assertEqual(self.check()["reason"], "dirty_receipt")
        self.write_receipt(status="failed", modules=[module("core", "failed")])
        self.assertEqual(self.check()["reason"], "receipt_not_passed")
        self.write_receipt()
        self.assertEqual(self.check()["reason"], "sidecar_missing")
        for label, text, reason in (
            ("version 2", None, "unsupported_sidecar_version"),
            ("version 0", None, "invalid_sidecar"),
            ("duplicate keys", '{"status": "complete", "status": "complete"}', "invalid_sidecar"),
            ("not an object", "[]", "invalid_sidecar"),
            ("not json", "{", "invalid_sidecar"),
            ("too large", " " * (gate.MAX_SIDECAR_BYTES + 1), "sidecar_too_large"),
            ("short pr_head", None, "invalid_sidecar"),
        ):
            with self.subTest(label):
                if label == "version 2":
                    self.write_sidecar(schema_version=gate.SIDECAR_SCHEMA_VERSION + 1)
                elif label == "version 0":
                    self.write_sidecar(schema_version=0)
                elif label == "short pr_head":
                    self.write_sidecar(pr_head=PR_HEAD[:7])
                else:
                    self.sidecar.write_text(text, encoding="utf-8")
                self.assertEqual(self.check()["reason"], reason)
        self.write_sidecar(legacy=True)
        other = self.folder / "elsewhere.json"
        other.write_bytes(self.sidecar.read_bytes())
        self.sidecar.unlink()
        self.assertTrue(gate.check_bound_receipt(self.receipt, sidecar_file=other, binding={"accept_legacy": True},
                                                 corroborated=True, expect_merge=HEAD)["ok"])

    def test_binding_options_merge_over_defaults_and_reject_bad_types(self):
        self.assertEqual(gate.binding_options(None), gate.BINDING_DEFAULTS)
        self.assertEqual(gate.binding_options({"receipt_binding": {"enabled": False}}),
                         {"enabled": False, "accept_legacy": False, "coach_strict": True})
        self.assertEqual(gate.binding_options({"receipt_binding": {"accept_legacy": True}}),
                         {"enabled": True, "accept_legacy": True, "coach_strict": True})
        self.assertEqual(gate.binding_options({"receipt_binding": {"coach_strict": False}}),
                         {"enabled": True, "accept_legacy": False, "coach_strict": False})
        for raw in ([], "on", {"enabled": 1}, {"accept_legacy": "no"}, {"coach_strict": "off"}):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                gate.binding_options({"receipt_binding": raw})

    def cli(self, *args):
        finished = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", str(SCRIPT), *map(str, args)],
                                  cwd=self.folder, capture_output=True, check=False, timeout=10)
        self.assertEqual(finished.stderr, b"")
        return finished.returncode, json.loads(finished.stdout)

    def test_cli_bound_mode_exit_codes(self):
        self.write_receipt()
        self.write_sidecar()
        base = ("--bound", "--receipt-file", self.receipt, "--expect-repo", REPO, "--expect-pr", 7,
                "--expect-pr-head", PR_HEAD[:7], "--expect-base", BASE, "--expect-slot", "core")
        code, result = self.cli(*base)
        self.assertEqual((code, result["ok"], result["provenance"]), (0, True, "bound"))
        code, result = self.cli(*base[:-1], "gui")
        self.assertEqual((code, result["reason"]), (1, "slot_mismatch"))
        self.assertEqual(self.cli(*base, "--expect-suite", "core")[0], 0)
        self.assertEqual(self.cli(*base, "--expect-merge", HEAD[:7])[0], 0)
        code, result = self.cli(*base, "--expect-merge", OTHER_HEAD)
        self.assertEqual((code, result["reason"]), (1, "merge_moved"))
        code, result = self.cli(*base, "--expect-suite", "gui")
        self.assertEqual((code, result["reason"]), (1, "scope_mismatch"))
        self.write_sidecar(legacy=True)
        code, result = self.cli("--bound", "--receipt-file", self.receipt, "--expect-merge", HEAD)
        self.assertEqual((code, result["reason"]), (1, "legacy_uncorroborated"))  # the CLI has no run record
        code, result = self.cli("--bound", "--receipt-file", self.receipt, "--no-legacy")
        self.assertEqual((code, result["reason"]), (1, "legacy_sidecar"))
        for argv in (("--receipt-file", self.receipt, "--expect-pr", 7),
                     ("--receipt-file", self.receipt, "--no-legacy"),
                     ("--bound",),
                     ("--bound", "--receipt-file", self.receipt, "--expect-head", HEAD),
                     ("--bound", "--receipt-file", self.receipt, "--expect-pr-head", "abc"),
                     ("--bound", "--receipt-file", self.receipt, "--expect-base", "z" * 40),
                     ("--bound", "--receipt-file", self.receipt, "--expect-merge", "z" * 40),
                     ("--receipt-file", self.receipt, "--expect-merge", HEAD),
                     ("--bound", "--receipt-file", self.receipt, "--expect-suite", "core"),
                     ("--bound", "--receipt-file", self.receipt, "--expect-slot", "core", "--expect-suite", "unit"),
                     ("--receipt-file", self.receipt, "--expect-suite", "core")):
            with self.subTest(argv=argv):
                code, result = self.cli(*argv)
                self.assertEqual((code, result["error"]), (2, "invalid_cli_args"))

    def test_input_digests_reuses_receipt_hash_and_preserves_verdicts_and_order(self):
        self.write_receipt()
        self.write_sidecar()
        valid_receipt = self.receipt.read_bytes()
        valid_sidecar = self.sidecar.read_bytes()

        cases = (
            ("valid", valid_receipt, valid_sidecar, self.expect(), (True, "bound", None)),
            ("tampered", valid_receipt + b"\n", valid_sidecar, self.expect(), (False, "bound", "receipt_digest_mismatch")),
            ("missing_sidecar", valid_receipt, None, self.expect(), (False, None, "sidecar_missing")),
        )
        for label, receipt_bytes, sidecar_bytes, options, expected_verdict in cases:
            with self.subTest(case=label):
                self.receipt.write_bytes(receipt_bytes)
                if sidecar_bytes is None:
                    if self.sidecar.exists():
                        self.sidecar.unlink()
                    expected_digests = [gate.receipt_digest(receipt_bytes)]
                else:
                    self.sidecar.write_bytes(sidecar_bytes)
                    expected_digests = [gate.receipt_digest(receipt_bytes), gate.receipt_digest(sidecar_bytes)]

                plain = self.check(**options)
                self.assertEqual((plain["ok"], plain["provenance"], plain["reason"]), expected_verdict)

                digests = []
                with patch.object(gate, "receipt_digest", wraps=gate.receipt_digest) as hashed:
                    cached = self.check(input_digests=digests, **options)
                self.assertEqual(cached, plain)
                self.assertEqual(digests, expected_digests)
                hashed_inputs = [call.args[0] for call in hashed.call_args_list]
                self.assertEqual(hashed_inputs.count(receipt_bytes), 1)
                self.assertEqual(len(hashed_inputs), len(expected_digests))

        # Legacy fixtures (both refused and accepted) keep identical verdicts, digest order, and single receipt hash.
        self.receipt.write_bytes(valid_receipt)
        self.write_sidecar(legacy=True)
        legacy_sidecar = self.sidecar.read_bytes()
        expected_legacy_digests = [gate.receipt_digest(valid_receipt), gate.receipt_digest(legacy_sidecar)]
        for label, options, expected_verdict in (
            ("legacy_refused", self.expect(), (False, "legacy", "legacy_sidecar")),
            ("legacy_accepted", {"binding": {"accept_legacy": True}, "corroborated": True, "expect_merge": HEAD},
             (True, "legacy", None)),
        ):
            with self.subTest(case=label):
                plain = self.check(**options)
                self.assertEqual((plain["ok"], plain["provenance"], plain["reason"]), expected_verdict)
                digests = []
                with patch.object(gate, "receipt_digest", wraps=gate.receipt_digest) as hashed:
                    cached = self.check(input_digests=digests, **options)
                self.assertEqual(cached, plain)
                self.assertEqual(digests, expected_legacy_digests)
                hashed_inputs = [call.args[0] for call in hashed.call_args_list]
                self.assertEqual(hashed_inputs.count(valid_receipt), 1)
                self.assertEqual(len(hashed_inputs), 2)

    def test_valid_repo_requires_alphanumeric_owner_start(self):
        for good in ("AriJaeKim/fleet-watch", "acme/widget.1", "acme/.github", "a/b"):
            with self.subTest(good=good):
                self.assertTrue(gate._valid_repo(good))
        for bad in ("", "owner", "./repo", "../repo", "owner/.", "owner/..",
                    "-owner/repo", "--flag/repo", ".owner/repo", "_owner/repo"):
            with self.subTest(bad=bad):
                self.assertFalse(gate._valid_repo(bad))


if __name__ == "__main__":
    unittest.main()
