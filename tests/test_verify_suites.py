"""Exercise the real CLI orchestration and gate reader with isolated commands."""
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
from pathlib import Path
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch

if __package__:
    from .test_gate_receipt import HEAD, OTHER_HEAD, gate
    from .test_verify_web_node import verify
else:
    from test_gate_receipt import HEAD, OTHER_HEAD, gate
    from test_verify_web_node import verify

CORE = ["rust", "desktop_rust", "desktop_frontend", "docs", "python", "web_node"]


def success(name, argv, cwd, **kwargs):
    check = dict(name=name, argv=argv, ran=int(name not in ("docs", "desktop_npm_ci")),
                 skipped=0, failed=0, returncode=0, seconds=0.01)
    if name == "mutation_spot_check":
        check["report"] = dict(ok=True, enabled=True, status="MUTANT_KILLED",
                               exit_code=0, baseline_exit_code=0, mutant_exit_code=1)
    return check


class VerifySuites(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.path = self.root / "receipt.json"
        (self.root / "tests").mkdir()
        (self.root / "tests" / "sample.test.js").touch()
        self.dependencies = self.root / "desktop" / "node_modules"
        for filename in (".bin/vitest", "jsdom/package.json", "typescript/bin/tsc"):
            path = self.dependencies / filename
            path.parent.mkdir(parents=True)
            path.touch()
        self.enterContext(patch.object(verify, "ROOT", self.root))
        self.git = self.enterContext(patch.object(verify, "git", side_effect=self.clean))

    @staticmethod
    def clean(command, *args):
        return HEAD.encode() if command == "rev-parse" else b""

    def invoke(self, *args, run=success, expected=0):
        self.out = StringIO()
        with patch.object(verify, "run", run), redirect_stdout(self.out), redirect_stderr(self.out):
            code = verify.main([*args, "--json", str(self.path)])
        self.assertEqual(code, expected, self.out.getvalue())
        return json.loads(self.path.read_bytes())

    def focused(self, report):
        self.assertEqual(report["core_lane"], "focused")
        self.assertNotIn("core", report["selected_suites"])
        self.assertNotIn("unittest discovery", json.dumps(report))
        self.assertEqual(gate.inspect_gate(receipt_file=self.path)["error"], "invalid_receipt_scope")

    def assert_core_receipt(self, report, status):
        self.assertEqual(report["core_lane"], "full_core")
        self.assertEqual(report["selected_suites"], ["core"])
        self.assertEqual(report["status"], status)
        inspected = gate.inspect_gate(receipt_file=self.path, expect_head=HEAD, include_suite_totals=True)
        self.assertEqual(inspected["status"], "complete", inspected)
        self.assertEqual(inspected["receipt_status"], status)
        self.assertEqual(inspected["suite_scope"]["core_lane"], "full_core")
        self.assertEqual(inspected["suite_totals"], report["suites"])

    def test_changed_only_receipt_and_rust_argv(self):
        with patch.object(verify.verify_rust, "workspace", return_value=(
                {"rust/lib/": "lib"}, {"lib": {"consumer"}, "consumer": set(), "other": set()})), \
                patch.object(verify.verify_rust, "changed_paths", return_value={"rust/lib/src/lib.rs"}):
            report = self.invoke("--base-sha", "topic", "--suite", "rust")
        self.focused(report)
        self.assertEqual(report["changed_base"], "topic")
        self.assertEqual(report["changed_path_count"], 1)
        self.assertEqual(report["selected_suites"], ["rust", "python"])
        self.assertEqual(report["checks"][0]["argv"][-5:],
                         ["tools/verify_rust.py", "-p", "consumer", "-p", "lib"])
        self.assertEqual(report["impact"]["skipped_crates"], ["other"])
        self.assertIn("skipped crates: other", self.out.getvalue())

    def test_python_impact_and_full_override(self):
        with patch.object(verify.verify_rust, "workspace", return_value=({}, {"lib": set()})), \
                patch.object(verify.verify_rust, "changed_paths", return_value={"tools/sample.py"}) as diff:
            report = self.invoke("--changed-only")
            self.focused(report)
            self.assertEqual([c["name"] for c in report["checks"]], ["docs", "python"])
            self.assertEqual(report["impact"]["skipped_crates"], ["lib"])
            self.assertEqual(report["changed_base"], "origin/dev")
            full = self.invoke("--full", "--changed-only", "--suite", "web")
            self.assert_core_receipt(full, "passed")
            self.assertEqual([c["name"] for c in full["checks"]], CORE)
            self.assertEqual(full["checks"][0]["argv"][-1], "tools/verify_rust.py")
            diff.assert_called_once()

    def test_impact_fallback_and_all_checks_focused(self):
        with patch.object(verify.verify_rust, "workspace", return_value=(
                {"rust/core/": "fw-core"}, {"fw-core": {"fw-cli", "fw-daemon"},
                "fw-cli": set(), "fw-daemon": set(), "other": set()})), \
                patch.object(verify.verify_rust, "changed_paths", side_effect=[
                    {"rust/core/lib.rs", "docs/guide.md"}, {"rust/Cargo.lock"}]):
            report = self.invoke("--changed-only")
            self.assertEqual([c["name"] for c in report["checks"]], CORE)
            self.focused(report)
            self.assert_core_receipt(self.invoke("--changed-only"), "passed")

    def test_default_and_explicit_core_accepted_by_gate(self):
        for args in ([], ["--suite", "core"], ["--suite", "core,core", "--serial"]):
            with self.subTest(args=args):
                report = self.invoke(*args)
                self.assertEqual([c["name"] for c in report["checks"]], CORE)
                self.assertEqual(report["selected_suites"], ["core"])
                self.assertEqual(report["core_lane"], "full_core")
                row, = report["modules"]
                self.assertEqual((row["suite"], row["name"]), ("core", "unittest discovery"))
                inspected = gate.inspect_gate(receipt_file=self.path, expect_head=HEAD,
                                              include_suite_totals=True, include_digest=True)
                self.assertEqual((inspected["status"], inspected["receipt_status"]), ("complete", "passed"))
                self.assertEqual(inspected["suite_totals"], {"core": {"ran": 5, "failed": 0, "skipped": 0}})
                sidecar = gate.build_sidecar(inspected, repo="owner/orbis", pr=1, pr_head=OTHER_HEAD,
                                             tested_base="c" * 40, tested_merge=HEAD, slot="core", suite="core")
                self.path.with_name(self.path.name + gate.SIDECAR_SUFFIX).write_text(json.dumps(sidecar))
                self.assertTrue(gate.check_bound_receipt(self.path, expect_slot="core")["ok"])

    def test_bound_core_rejects_checks_that_contradict_a_pass(self):
        report = self.invoke()
        inspected = gate.inspect_gate(receipt_file=self.path, include_digest=True)
        checks = report["checks"]
        web, python = checks[-1], checks[-2]
        for label, changed in (
            ("missing web", [*checks[:-2], dict(python, ran=2)]),
            ("failed web", [*checks[:-1], dict(web, failed=1, returncode=1)]),
            ("nonzero exit", [*checks[:-1], dict(web, returncode=1)]),
            ("boolean exit", [*checks[:-1], dict(web, returncode=False)]),
            ("failed status", [*checks[:-1], dict(web, status="failed")]),
            ("unexecuted python", [*checks[:-2], dict(python, executed=False), web]),
            ("no python tests", [*checks[:-2], dict(python, ran=0), dict(web, ran=2)]),
            ("guard instead of web", [*checks[:-1], dict(web, name="mutation_spot_check")]),
            ("duplicate", [*checks, checks[3]]),
            ("wrong total", [*checks[:-1], dict(web, ran=2)]),
            ("missing checks", None),
        ):
            with self.subTest(label=label):
                altered = dict(report, checks=changed)
                if changed is None:
                    del altered["checks"]
                self.assert_invalid_bound_report(altered, inspected)

    def assert_invalid_bound_report(self, altered, inspected):
        data = json.dumps(altered).encode()
        self.path.write_bytes(data)
        # Bind the passing verdict to these exact bytes, even when inspection would refuse them.
        sidecar = gate.build_sidecar(
            dict(inspected, receipt_sha256=gate.receipt_digest(data)), repo="owner/orbis", pr=1,
            pr_head=OTHER_HEAD, tested_base="c" * 40, tested_merge=HEAD, slot="core", suite="core")
        self.path.with_name(self.path.name + gate.SIDECAR_SUFFIX).write_text(json.dumps(sidecar))
        result = gate.check_bound_receipt(self.path, expect_slot="core", require_bound=True)
        self.assertEqual((result["ok"], result["reason"]), (False, "invalid_receipt_scope"))

    def test_passing_core_cannot_hide_an_unsuccessful_preflight(self):
        self.dependencies.rename(self.root / "unavailable")
        report = self.invoke()
        inspected = gate.inspect_gate(receipt_file=self.path, include_digest=True)
        for changes in ({"returncode": 7}, {"returncode": False}, {"returncode": 0.0},
                        {"executed": False}, {"failed": 1}, {"status": "failed"}, {"name": "docs"}):
            with self.subTest(changes=changes):
                preflight = dict(report["preflight"], **changes)
                self.assert_invalid_bound_report(dict(report, preflight=preflight), inspected)
        for malformed in (None, [], {}, {"name": "desktop_npm_ci"}):
            with self.subTest(preflight=malformed):
                self.assert_invalid_bound_report(dict(report, preflight=malformed), inspected)

    def test_individual_suites_and_aliases(self):
        for selection, checks in [
            ("rust", ["rust"]), ("desktop", CORE[1:3]), ("desktop_rust", ["desktop_rust"]),
            ("desktop_frontend", ["desktop_frontend"]), ("docs", ["docs"]), ("python", ["python"]),
            ("web", ["web_node"]),
        ]:
            with self.subTest(selection=selection):
                report = self.invoke("--suite", selection)
                self.focused(report)
                self.assertEqual(report["selected_suites"], [selection])
                self.assertEqual([c["name"] for c in report["checks"]], checks)
                self.assertEqual([m["name"] for m in report["modules"]], checks)
                self.assertEqual(list(report["suites"]), [selection])

    def test_overlapping_flags_deduplicate_in_canonical_order(self):
        report = self.invoke("--suite", "web, desktop_frontend,rust", "--suite", "desktop,web,desktop_rust")
        self.focused(report)
        self.assertEqual(report["selected_suites"], ["rust", "desktop", "web"])
        self.assertEqual([c["name"] for c in report["checks"]], CORE[:3] + ["web_node"])
        self.assertEqual(report["suites"]["desktop"]["ran"], 2)

    def test_union_of_splits_and_mixed_core_never_mint_full_receipts(self):
        for flags in ("python,web,docs,desktop,rust", "core,docs", "core,rust"):
            with self.subTest(flags=flags):
                report = self.invoke("--suite", flags)
                self.assertEqual([c["name"] for c in report["checks"]], CORE)
                self.focused(report)

    def test_invalid_arguments_rejected_before_snapshot_or_launch(self):
        for args in (["--suite", "nope"], ["--suite", "core,unknown"], ["--suite", "rust,,web"],
                     ["--suite", ""], ["--max-workers", "0"], ["--core-timeout", "-1"]):
            with self.subTest(args=args), redirect_stderr(StringIO()), self.assertRaises(SystemExit) as error:
                verify.main(args)
            self.assertEqual(error.exception.code, 2)
        self.git.assert_not_called()

    def test_npm_setup_only_for_consumers_and_before_all_workers(self):
        self.dependencies.rename(self.root / "unavailable")
        calls = []

        def record(name, argv, cwd, **kwargs):
            calls.append((name, kwargs["deadline"]))
            return success(name, argv, cwd)

        self.invoke("--suite", "desktop_rust,docs", run=record)
        self.assertCountEqual([name for name, _ in calls], ["desktop_rust", "docs"])
        for selection in ("web", "desktop_frontend", "python"):
            calls.clear()
            self.invoke("--suite", selection, run=record)
            self.assertEqual(calls[0][0], "desktop_npm_ci")
        calls.clear()
        report = self.invoke("--core-timeout", "20", run=record)
        self.assertEqual(calls[0][0], "desktop_npm_ci")
        self.assertCountEqual([name for name, _ in calls[1:]], CORE)
        self.assertEqual(len({deadline for _, deadline in calls}), 1)
        self.assertEqual(report["preflight"]["returncode"], 0)
        self.assert_core_receipt(report, "passed")
        result = verify.run("desktop_npm_ci", [*verify.PYTHON, "-c", "pass"])
        self.assertEqual(result["returncode"], 0)

    def test_preflight_failure_stops_before_workers(self):
        (self.dependencies / "jsdom" / "package.json").unlink()

        def fail(name, argv, cwd, **kwargs):
            self.assertEqual(name, "desktop_npm_ci")
            return dict(success(name, argv, cwd), failed=1, returncode=7)

        report = self.invoke("--suite", "core", run=fail, expected=1)
        self.assert_core_receipt(report, "failed")
        self.assertEqual(report["preflight"]["returncode"], 7)
        self.assertEqual(report["checks"], [])
        self.focused(self.invoke("--suite", "core,rust", run=fail, expected=1))

    def test_launch_failure_preserves_requested_scope(self):
        original = verify.run

        def missing(name, argv, cwd, **kwargs):
            if name == "rust":
                return original(name, [str(self.root / "missing-cargo")], cwd, **kwargs)
            return success(name, argv, cwd)

        report = self.invoke("--suite", "core", run=missing, expected=1)
        self.assertFalse(report["checks"][0]["executed"])
        self.assert_core_receipt(report, "failed")
        self.focused(self.invoke("--suite", "rust", run=missing, expected=1))

    def test_missing_or_duplicated_results_fail_closed(self):
        rows = [success(name, [], self.root) for name in CORE]
        for results in (rows[:-1], rows[:-1] + [rows[0]]):
            with patch.object(verify.suites, "execute", return_value=results):
                self.assert_core_receipt(self.invoke(expected=1), "failed")

    def test_supplemental_guardrails_preserve_scope_and_require_complete_suite(self):
        guard = success("mutation_spot_check", [], self.root)
        with patch.object(verify, "run_guardrail_checks", return_value=([guard], {})):
            report = self.invoke("--suite", "docs,web", "--guardrails", "--max-workers", "2")
            self.focused(report)
            self.assertEqual(report["selected_suites"], ["docs", "web", "guardrails"])
            self.assertEqual(report["suites"]["guardrails"]["ran"], 1)
            self.assertEqual(report["suites"]["web"]["ran"], 1)
            self.assert_core_receipt(self.invoke("--guardrails"), "passed")
            incomplete = [success(name, [], self.root) for name in CORE[:-1]]
            with patch.object(verify.suites, "execute", return_value=incomplete):
                self.assert_core_receipt(self.invoke("--guardrails", expected=1), "failed")
            guard.update(returncode=1, failed=1)
            self.assert_core_receipt(self.invoke("--guardrails", expected=1), "failed")
            guard.update(returncode=0, failed=0, ran=0, skipped=1)
            self.assert_core_receipt(self.invoke("--guardrails", expected=1), "failed")

    def test_bound_guardrail_must_agree_with_its_nested_report(self):
        guard = success("mutation_spot_check", [], self.root)
        with patch.object(verify, "run_guardrail_checks", return_value=([guard], {})):
            report = self.invoke("--guardrails")
        self.assert_core_receipt(report, "passed")
        inspected = gate.inspect_gate(receipt_file=self.path, include_digest=True)
        nested = report["checks"][-1].pop("report")
        self.assert_invalid_bound_report(report, inspected)
        for changes in (dict(ok=False, status="MUTANT_SURVIVED", exit_code=1), dict(ok=False),
                        dict(enabled=False), dict(status="MUTANT_SURVIVED"), dict(exit_code=1),
                        dict(mutant_exit_code=0), dict(baseline_exit_code=False), dict(blocked=True),
                        dict(violations=["failure"])):
            with self.subTest(changes=changes):
                report["checks"][-1]["report"] = dict(nested, **changes)
                self.assert_invalid_bound_report(report, inspected)

    def test_bound_guardrail_declaration_requires_an_executed_guard(self):
        guard = dict(success("protected_path_gate", [], self.root),
                     report=dict(ok=True, enabled=True, violations=[]))
        settings = {"protected_path_overlay_and_diff_gate": True}
        with patch.object(verify, "run_guardrail_checks", return_value=([guard], settings)):
            report = self.invoke("--guardrails")
        self.assert_core_receipt(report, "passed")
        inspected = gate.inspect_gate(receipt_file=self.path, include_digest=True)
        report["checks"].pop()
        report["checks"][CORE.index("python")]["ran"] += 1
        self.assert_invalid_bound_report(report, inspected)

    def test_signed_guard_uses_a_receipt_path_instead_of_a_nested_report(self):
        guard = dict(success("signed_junit_receipt", [], self.root), receipt="signed.json")
        with patch.object(verify, "run_guardrail_checks", return_value=([guard], {})):
            report = self.invoke("--guardrails")
        self.assert_core_receipt(report, "passed")
        inspected = gate.inspect_gate(receipt_file=self.path, include_digest=True)
        del report["checks"][-1]["receipt"]
        self.assert_invalid_bound_report(report, inspected)

    def test_guardrail_diff_must_describe_the_tested_head(self):
        diff = dict(ok=True, enabled=True, violations=[], base_sha=OTHER_HEAD, head_sha=HEAD)
        guard = dict(success("sabotage_diff_gate", [], self.root), report=diff)
        with patch.object(verify, "run_guardrail_checks", return_value=([guard], {})):
            report = self.invoke("--guardrails")
        self.assert_core_receipt(report, "passed")
        inspected = gate.inspect_gate(receipt_file=self.path, include_digest=True)
        report["checks"][-1]["report"]["head_sha"] = OTHER_HEAD
        self.assert_invalid_bound_report(report, inspected)

    def test_guardrail_skips_cannot_hide_an_all_skipped_core_check(self):
        guards = [success("mutation_spot_check", [], self.root),
                  verify._disabled_check("signed_junit_receipt", [])]
        with patch.object(verify, "run_guardrail_checks", return_value=(guards, {})):
            report = self.invoke("--guardrails")
        self.assert_core_receipt(report, "passed")
        # Move the skip to Python while keeping all aggregate counts identical.
        report["checks"].pop()
        report["checks"][CORE.index("python")]["skipped"] = 1
        self.path.write_text(json.dumps(report), encoding="utf-8")
        self.assertEqual(gate.inspect_gate(receipt_file=self.path)["error"], "invalid_receipt_scope")

    def test_empty_web_discovery_fails_core(self):
        (self.root / "tests" / "sample.test.js").unlink()
        self.assert_core_receipt(self.invoke(expected=1), "failed")
        self.assertIn("no tests", self.out.getvalue())

    def test_failed_check_in_full_run_reaches_gate_as_failure(self):
        def failing(name, argv, cwd, **kwargs):
            result = success(name, argv, cwd)
            if name == "desktop_rust":
                result.update(returncode=101, failed=1)
            return result

        report = self.invoke(run=failing, expected=1)
        self.assertEqual(report["suites"]["core"]["failed"], 1)
        self.assertEqual(report["modules"][0]["status"], "failed")
        self.assertEqual(gate.inspect_gate(receipt_file=self.path)["receipt_status"], "failed")

    def test_serial_streaming_and_one_worker(self):
        caller = threading.current_thread()

        def check_live(name, argv, cwd, *, emit, deadline, abort, env):
            self.assertIs(threading.current_thread(), caller)
            emit(name + "\n")
            self.assertTrue(self.out.getvalue().endswith(name + "\n"))
            return success(name, argv, cwd)

        for flags in (["--serial"], ["--max-workers", "1"], ["--serial", "--max-workers", "4"]):
            self.invoke("--suite", "web,rust", *flags, run=check_live)
            self.assertTrue(self.out.getvalue().startswith("rust\nweb_node\n"))
            self.assertNotIn("=== [", self.out.getvalue())

    def test_two_workers_overlap_and_respect_limit(self):
        rounds = threading.Barrier(2, timeout=10)
        workers = set()

        def paired(name, argv, cwd, **kwargs):
            workers.add(threading.current_thread())
            rounds.wait()
            return success(name, argv, cwd)

        self.invoke("--suite", "docs,python,web,rust", "--max-workers", "2", run=paired)
        self.assertEqual(len(workers), 2)

    def test_default_parallel_logs_follow_selection_despite_reverse_completion_and_failure(self):
        done = threading.Event()

        def reversed_finish(name, argv, cwd, *, emit, deadline, abort, env):
            emit(f"{name} first\n")
            if name == "docs":
                self.assertTrue(done.wait(5))
            emit(f"{name} last\n")
            if name == "web_node":
                done.set()
                return dict(success(name, argv, cwd), returncode=9, failed=1)
            return success(name, argv, cwd)

        report = self.invoke("--suite", "web,docs", run=reversed_finish, expected=1)
        self.assertEqual(report["status"], "failed")
        self.assertIn("=== [docs] PASS (0.010s) ===\ndocs first\ndocs last\n\n"
                      "=== [web_node] FAIL (0.010s) ===\nweb_node first\nweb_node last\n", self.out.getvalue())

    def test_cargo_worker_runs_python_last_while_independent_suites_overlap(self):
        overlap = threading.Barrier(4, timeout=10)
        cargo = []

        def coordinated(name, argv, cwd, **kwargs):
            if name in ("rust", "desktop_rust", "python"):
                cargo.append((name, threading.current_thread()))
            if name in ("rust", "desktop_frontend", "docs", "web_node"):
                overlap.wait()
            return success(name, argv, cwd)

        report = self.invoke("--suite", "core", "--max-workers", "4", run=coordinated)
        self.assertEqual([name for name, _ in cargo], ["rust", "desktop_rust", "python"])
        self.assertEqual(len({worker for _, worker in cargo}), 1)
        self.assertEqual([check["name"] for check in report["checks"]], CORE)
        headers = [line.split()[1] for line in self.out.getvalue().splitlines() if line.startswith("=== [")]
        self.assertEqual(headers, [f"[{name}]" for name in CORE])

    def test_bytecode_during_parallel_run_fails_even_with_green_children(self):
        old = self.root / "old.pyc"
        old.touch()

        def mutate(name, argv, cwd, **kwargs):
            if name == "docs":
                cache = self.root / "__pycache__"
                cache.mkdir()
                (cache / "new.pyc").touch()
                old.write_bytes(b"changed")
            return success(name, argv, cwd)

        report = self.invoke(run=mutate, expected=1)
        self.assertEqual(report["new_bytecode_caches"], ["__pycache__"])
        self.assertEqual(report["new_bytecode_files"], ["__pycache__/new.pyc", "old.pyc"])
        self.assertEqual(gate.inspect_gate(receipt_file=self.path)["receipt_status"], "failed")

    def test_git_head_or_status_drift_fails(self):
        for final in ([OTHER_HEAD.encode()], [HEAD.encode(), b"?? new"]):
            self.git.side_effect = [HEAD.encode(), b"", *final]
            report = self.invoke("--suite", "docs,web", expected=1)
            self.assertTrue(report["dirty"])
            self.assertEqual(report["status"], "failed")

    def test_parallel_interrupt_stops_both_trees_and_skips_cargo_and_queued_groups(self):
        original = verify.run
        ready = {name: threading.Event() for name in ("rust", "desktop_frontend")}
        launched = []
        child = "import time; print('ready', flush=True); time.sleep(15)"
        script = ("import subprocess,sys,time; "
                  f"subprocess.Popen([sys.executable, '-I', '-B', '-c', {child!r}]); "
                  "time.sleep(15)")

        def hang(name, argv, cwd, *, emit, **kwargs):
            launched.append(name)
            if name not in ready:
                return success(name, argv, cwd)

            def observe(line):
                if line.strip() == "ready":
                    ready[name].set()
                emit(line)

            return original(name, [*verify.PYTHON, "-c", script], cwd, emit=observe, **kwargs)

        def interrupt():
            for event in ready.values():
                self.assertTrue(event.wait(10))
            raise KeyboardInterrupt

        start = time.monotonic()
        with patch("concurrent.futures.Future.result", side_effect=interrupt):
            with self.assertRaises(KeyboardInterrupt):
                self.invoke("--max-workers", "2", run=hang)
        self.assertLess(time.monotonic() - start, 10)
        self.assertCountEqual(launched, ready)

    def test_stop_tree_skips_fallback_after_job_success_and_tolerates_denied_kill(self):
        proc = Mock()
        proc.kill.side_effect = PermissionError
        with patch.object(verify.suites, "_kernel", create=True) as kernel:
            kernel.TerminateJobObject.return_value = True
            verify.suites.stop_tree(proc, 42)
            proc.kill.assert_not_called()
            kernel.TerminateJobObject.side_effect = OSError
            verify.suites.stop_tree(proc, 42)
            proc.kill.assert_called_once_with()

    def test_no_deadline_job_and_late_timer_cannot_kill_reaped_pid(self):
        suites = verify.suites
        proc = Mock()
        proc.poll.return_value = 0
        abort = suites.Abort()
        with (patch.object(suites, "os", name="nt") as system,
              patch.object(suites, "windows_job", return_value=42) as job,
              patch.object(suites, "_kernel", create=True) as kernel,
              patch.object(suites, "stop_tree") as stop,
              patch.object(suites.threading, "Timer") as timer):
            system.name = "nt"
            with suites.watchdog(proc, None, abort) as wait:
                job.assert_called_once_with(proc)
                self.assertEqual(wait(), (0, False))
            kernel.CloseHandle.assert_called_once_with(42)
            with suites.watchdog(proc, time.monotonic() + 60, abort) as wait:
                self.assertEqual(wait(), (0, False))
                timer.call_args.args[1]()
                abort.cancel()
            stop.assert_not_called()

    def test_cancelled_run_skips_popen_and_normal_run_disconnects_stdin(self):
        abort = verify.suites.Abort()
        abort.cancel()
        with patch.object(verify.subprocess, "Popen", wraps=verify.subprocess.Popen) as popen:
            command = [*verify.PYTHON, "-c", "pass"]
            self.assertFalse(verify.run("docs", command, abort=abort)["executed"])
            popen.assert_not_called()
            self.assertEqual(verify.run("docs", command)["returncode"], 0)
            self.assertEqual(popen.call_args.kwargs["stdin"], verify.subprocess.DEVNULL)

    def test_shared_timeout_kills_parallel_process_trees_and_prevents_queued_launches(self):
        original = verify.run
        child = "import time; time.sleep(15)"
        parent = ("import subprocess,sys,time; "
                  f"subprocess.Popen([sys.executable, '-I', '-B', '-c', {child!r}]); "
                  "print('spawned', flush=True); time.sleep(15)")

        def hang(name, argv, cwd, **kwargs):
            return original(name, [*verify.PYTHON, "-c", parent], cwd, **kwargs)

        start = time.monotonic()
        report = self.invoke("--suite", "core", "--core-timeout", "3", "--max-workers", "2", run=hang, expected=1)
        self.assertLess(time.monotonic() - start, 10)
        self.assert_core_receipt(report, "failed")
        self.assertEqual([c["returncode"] for c in report["checks"]], [124] * 6)
        self.assertEqual(self.out.getvalue().count("spawned"), 2)
        self.assertEqual(self.out.getvalue().count("timeout before launch"), 4)

    def test_timeout_when_launcher_exits_but_its_child_holds_the_pipe(self):
        script = ("import subprocess,sys; "
                  "subprocess.Popen([sys.executable, '-I', '-B', '-c', 'import time; time.sleep(15)']); "
                  "print('started', flush=True)")
        start = time.monotonic()
        log = StringIO()
        row = verify.run("docs", [*verify.PYTHON, "-c", script], emit=log.write, deadline=start + 3)
        self.assertIn("started", log.getvalue())
        self.assertLess(time.monotonic() - start, 10)
        self.assertEqual(row["returncode"], 124)


if __name__ == "__main__":
    unittest.main()
