"""Receipt sidecar identity, provenance and digest checks."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import test_gate_receipt as receipts
from test_gate_receipt import CORE_SCOPE, HEAD, OTHER_HEAD, SCRIPT, gate, module

REPO = "Owner/fleet-watch"
PR_HEAD = "d" * 40
BASE = "c" * 40
BOUND_FIELDS = {"ok", "provenance", "reason", "identity", "suite_totals", "suite_scope"}


class BoundReceiptTests(unittest.TestCase):
    """A sidecar binds a receipt to one PR head, base, tested merge, slot, scope and receipt content digest."""

    write_receipt = receipts.GateReceiptTests.write_receipt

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

    def test_guardrails_require_a_scope_that_validates_them(self):
        commands = gate.FAST_CORE_COMMANDS["fast_docs"]
        fast_docs = dict(core_lane="fast_docs", changed_path_count=1, core_pr_base=BASE, core_pr_head=PR_HEAD,
                         modules=[dict(module("core", cwd=cwd, argv=argv), name=name) for name, cwd, argv in commands],
                         core_commands=[dict(cwd=cwd, argv=argv) for _, cwd, argv in commands])
        mutation = dict(name="mutation_spot_check", status="passed", returncode=0, ran=1, skipped=0, failed=0,
                        report=dict(ok=False, enabled=True, status="MUTANT_SURVIVED", exit_code=1))
        for suite in ("core", "gui", "integration"):
            receipt = self.write_receipt(selected=(suite,), **(fast_docs if suite == "core" else {}))
            sidecar = self.write_sidecar(suite=suite, slot=suite)
            self.assertTrue(self.check(**self.expect(expect_slot=suite))["ok"], suite)
            for extra in (dict(checks=[mutation]), dict(safety_guardrails={"mutation_and_drift_canaries": True})):
                with self.subTest(suite=suite, fields=list(extra)):
                    data = json.dumps(dict(receipt, **extra)).encode()
                    self.receipt.write_bytes(data)
                    bound = dict(sidecar, receipt_sha256=gate.receipt_digest(data))
                    self.sidecar.write_text(json.dumps(bound), encoding="utf-8")
                    result = self.check(**self.expect(expect_slot=suite))
                    self.assertEqual((result["ok"], result["reason"]), (False, "invalid_receipt_scope"))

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
