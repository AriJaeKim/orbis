"""Validate receipt rows, suite totals and execution scope."""
import ntpath
import re
from .receipt_input import (SHA, SUITES, COUNT_KEYS, FIXED_MODULES, FULL_CORE, FAST_CORE_TESTS,
    FAST_CORE_COMMANDS, CORE_LANE_FIELDS, GUI_MODULE, MODULE_STATUS, TEST_ID, RUNNER_LINE, FULL_SHA,
    InputError, clean_text, safe_path, _strict_loads, _positive)

# The reader must independently establish the scope promised by verify_suites.receipt.
CORE_CHECKS = {"rust", "desktop_rust", "desktop_frontend", "docs", "python", "web_node"}
GUARDRAILS = {"sabotage_diff_gate", "protected_path_gate", "mutation_spot_check", "signed_junit_receipt"}
_BAD_TOOL_STATUSES = frozenset({"INVALID", "BLOCKED", "FAIL", "FAILED", "ERROR", "NO_CHANGE",
                                "MUTANT_SURVIVED", "BEFORE_DID_NOT_FAIL", "AFTER_FAILED"})


def _receipt_row(data):
    try:
        row = _strict_loads(data)
    except (ValueError, RecursionError):
        raise InputError("invalid_receipt_json") from None
    if (not isinstance(row, dict) or not isinstance(row.get("head"), str)
            or not SHA.fullmatch(row["head"]) or type(row.get("dirty")) is not bool
            or row.get("status") not in ("passed", "failed")):
        raise InputError("invalid_receipt_schema")
    return row


def _validated_receipt(data):
    """(row, effective status, suite scope, suite totals) of receipt bytes parsed and checked once."""
    row = _receipt_row(data)
    scope, totals = _suite_scope(row)
    status = "failed" if _bytecode_failed(row) else row["status"]
    return row, status, scope, totals


def _receipt(data, *, include_suite_totals=False):
    row, status, scope, totals = _validated_receipt(data)
    parsed = (row["head"].lower(), row["dirty"], status, scope, _receipt_last_test(row["modules"]))
    return (*parsed, totals) if include_suite_totals else parsed


def _bytecode_failed(row):
    caches = row.get("new_bytecode_caches")
    files = row.get("new_bytecode_files")
    error = row.get("bytecode_scan_error")
    if ("bytecode_scan_error" not in row or (error is not None and not clean_text(error))
            or any(not isinstance(paths, list) or any(not safe_path(path) for path in paths)
                   for paths in (caches, files))):
        raise InputError("invalid_receipt_schema")
    return bool(caches or files or error)


def _counts(row):
    if (not isinstance(row, dict) or any(type(row.get(key)) is not int or row[key] < 0 for key in COUNT_KEYS)
            or row["skipped"] > row["ran"]):
        raise InputError("invalid_receipt_scope")
    return {key: row[key] for key in COUNT_KEYS}


def _module_counts(module, selected, names, receipt_status, fast_commands):
    if not isinstance(module, dict):
        raise InputError("invalid_receipt_scope")
    suite, name, status = module.get("suite"), module.get("name"), module.get("status")
    if (suite not in selected or not isinstance(name, str) or status not in MODULE_STATUS
            or (receipt_status == "passed" and status != "passed")):
        raise InputError("invalid_receipt_scope")
    if suite == "gui":
        valid_name = clean_text(name) and GUI_MODULE.fullmatch(name)
    elif suite == "core" and fast_commands:
        valid_name = name in fast_commands
    else:
        valid_name = name == FIXED_MODULES[suite]
    if not valid_name or (suite, name) in names or not _valid_seconds(module):
        raise InputError("invalid_receipt_scope")
    names.add((suite, name))

    counts = _counts(module)
    attempts = module.get("attempts")
    if not isinstance(attempts, list) or not attempts:
        raise InputError("invalid_receipt_scope")
    for attempt in attempts:
        attempt_counts = _counts(attempt)
        attempt_status = attempt.get("status")
        returncode = attempt.get("returncode")
        if (attempt_status not in MODULE_STATUS or not _valid_seconds(attempt)
                or (returncode is not None and type(returncode) is not int)
                or (attempt_status == "passed" and (returncode != 0 or attempt_counts["failed"]))):
            raise InputError("invalid_receipt_scope")
    final = attempts[-1]
    if _counts(final) != counts or final.get("status") != status:
        raise InputError("invalid_receipt_scope")
    if fast_commands:
        cwd, command = fast_commands[name]
        argv = final.get("argv")
        if (len(attempts) != 1 or final.get("cwd") != cwd or not isinstance(argv, list)
                or not argv or not all(clean_text(arg) and arg for arg in argv)):
            raise InputError("invalid_receipt_scope")
        executable = command[0]
        if executable == "python" and (not safe_path(argv[0]) or not re.fullmatch(
                r"python(?:\d+(?:\.\d+)*)?(?:\.exe)?", ntpath.basename(argv[0]), re.I)):
            raise InputError("invalid_receipt_scope")
        if (executable != "python" and argv[0] not in (executable, executable + ".cmd")
                or name == "vitest run" and (not safe_path(argv[-1]) or ntpath.basename(argv[-1]) != "vitest.json")
                or tuple(argv[1:-1] if name == "vitest run" else argv[1:]) != command[1:]
                or status == "passed" and name in FAST_CORE_TESTS and executed(counts) <= 0):
            raise InputError("invalid_receipt_scope")
    return suite, counts


def _valid_seconds(record):
    return "seconds" not in record or (type(record["seconds"]) in (int, float)
                                       and (record["seconds"] == 0 or _positive(record["seconds"])))


def _successful_exit(check):
    # The runner omits executed on normal completion. A JSON false is not exit code zero.
    return (isinstance(check, dict) and check.get("executed", True) is True
            and type(check.get("returncode")) is int and check["returncode"] == 0)


def guardrail_report_contradicts_pass(name, parsed, *, expect_enabled=True, expected_status=None):
    """Check the tool's own evidence both when producing and when reading a receipt."""
    if (not isinstance(parsed, dict) or parsed.get("ok") is not True
            or (expect_enabled and parsed.get("enabled") is not True)):
        return True
    raw_status = parsed.get("status")
    norm_status = raw_status.strip().upper() if isinstance(raw_status, str) else None
    want_status = "MUTANT_KILLED" if expected_status is None and name == "mutation_spot_check" else expected_status
    bad_status = (want_status is not None and norm_status != want_status) or (raw_status is not None and (
        norm_status is None or norm_status in _BAD_TOOL_STATUSES or (expect_enabled and norm_status == "DISABLED")))
    bad_exit = "exit_code" in parsed and (type(parsed["exit_code"]) is not int or parsed["exit_code"] != 0)
    bad_diff = parsed.get("violations", []) != []
    if name == "protected_path_gate":
        bad_diff = parsed.get("violations") != []
    if name == "sabotage_diff_gate":
        commits = (parsed.get("base_sha"), parsed.get("head_sha"))
        bad_diff = parsed.get("violations") != [] or not all(
            isinstance(s, str) and FULL_SHA.fullmatch(s) for s in commits)
    is_mut = (want_status == "MUTANT_KILLED" or norm_status == "MUTANT_KILLED"
              or any(k in parsed for k in ("mutant_exit_code", "baseline_exit_code", "mutation")))
    exits = {"exit_code": 0, "mutant_exit_code": 1, "baseline_exit_code": 0}
    bad_mut = is_mut and (norm_status != "MUTANT_KILLED" or any(
        type(parsed.get(k)) is not int or parsed[k] != v for k, v in exits.items()))
    return (bad_status or bad_exit or bad_diff or bad_mut or bool(parsed.get("error"))
            or parsed.get("blocked") is True or parsed.get("no_change") is True)


def _validate_core_pass(row, totals):
    """Reconcile the individual commands with the single CORE discovery module."""
    checks = row.get("checks")
    if not isinstance(checks, list):
        raise InputError("invalid_receipt_scope")
    names = set()
    actual = dict.fromkeys(COUNT_KEYS, 0)
    guard_ran = False
    for check in checks:
        if not _successful_exit(check):
            raise InputError("invalid_receipt_scope")
        name = check.get("name")
        if not isinstance(name, str) or name in names or (name not in CORE_CHECKS and name not in GUARDRAILS):
            raise InputError("invalid_receipt_scope")
        names.add(name)
        # verify._disabled_check records a skipped supplemental command, not a test.
        if name in GUARDRAILS and check.get("status") == "disabled":
            if ("report" in check or "receipt" in check
                    or any(type(check.get(k)) is not int or check[k] != int(k == "skipped") for k in COUNT_KEYS)):
                raise InputError("invalid_receipt_scope")
            actual["skipped"] += 1
            continue
        counts = _counts(check)
        if (check.get("status", "passed") != "passed" or counts["failed"]
                or name != "docs" and executed(counts) <= 0):
            raise InputError("invalid_receipt_scope")
        if name in GUARDRAILS:
            report = check.get("report")
            if name == "signed_junit_receipt":
                if "report" in check or not safe_path(check.get("receipt")):
                    raise InputError("invalid_receipt_scope")
            elif (guardrail_report_contradicts_pass(name, report)
                  or (name == "sabotage_diff_gate" and report["head_sha"] != row["head"])):
                raise InputError("invalid_receipt_scope")
            guard_ran = True
        for key in COUNT_KEYS:
            actual[key] += counts[key]
    guards_required = "safety_guardrails" in row or bool(names & GUARDRAILS)
    if not CORE_CHECKS <= names or (guards_required and not guard_ran) or actual != totals:
        raise InputError("invalid_receipt_scope")


def _suite_scope(row):
    selected = row.get("selected_suites")
    suites, modules = row.get("suites"), row.get("modules")
    changed = row.get("changed_base")
    if (not isinstance(selected, list) or not selected or any(suite not in SUITES for suite in selected)
            or len(set(selected)) != len(selected)
            or not isinstance(suites, dict) or suites.keys() != set(selected) or not isinstance(modules, list)
            or "changed_base" not in row
            or (changed is not None and (not clean_text(changed) or not changed or "gui" not in selected))):
        raise InputError("invalid_receipt_scope")

    lane = row.get("core_lane", FULL_CORE)
    if not isinstance(lane, str) or lane not in (FULL_CORE, *FAST_CORE_COMMANDS):
        raise InputError("invalid_receipt_scope")
    fast_commands = {name: (cwd, argv) for name, cwd, argv in FAST_CORE_COMMANDS.get(lane, ())}
    # Only full CORE can reconcile guardrail evidence with the suite totals.
    if row["status"] == "passed" and (fast_commands or "core" not in selected):
        checks = row.get("checks", [])
        if ("safety_guardrails" in row or not isinstance(checks, list)
                or any(not isinstance(check, dict) or not isinstance(check.get("name"), str)
                       or check["name"] in GUARDRAILS for check in checks)):
            raise InputError("invalid_receipt_scope")

    if fast_commands:
        count = row.get("changed_path_count")
        if (selected != ["core"] or type(count) is not int or count <= 0
                or any(not isinstance(row.get(key), str) or not FULL_SHA.fullmatch(row[key])
                       for key in ("core_pr_base", "core_pr_head"))):
            raise InputError("invalid_receipt_scope")

    # Keep only verifier-owned suite labels and counts in the result.
    ordered = [suite for suite in SUITES if suite in selected]
    module_counts = dict.fromkeys(ordered, 0)
    totals = {suite: dict.fromkeys(COUNT_KEYS, 0) for suite in ordered}
    names = set()
    for module in modules:
        suite, counts = _module_counts(module, selected, names, row["status"], fast_commands)
        module_counts[suite] += 1
        for key in COUNT_KEYS:
            totals[suite][key] += counts[key]

    for suite in ordered:
        if _counts(suites[suite]) != totals[suite] or (module_counts[suite] == 0 and changed is None):
            raise InputError("invalid_receipt_scope")
        if suite != "gui" and not fast_commands and module_counts[suite] != 1:
            raise InputError("invalid_receipt_scope")
        # An empty --changed GUI selection is represented by no modules.
        if row["status"] == "passed" and module_counts[suite] and totals[suite]["ran"] == 0:
            raise InputError("invalid_receipt_scope")

    # Setup is recorded separately and never contributes to test totals.
    if "core" in selected and row["status"] == "passed" and "preflight" in row:
        setup = row["preflight"]
        if (not _successful_exit(setup) or setup.get("name") != "desktop_npm_ci"
                or setup.get("status", "passed") != "passed" or _counts(setup)["failed"]):
            raise InputError("invalid_receipt_scope")

    if fast_commands:
        actual = [module["name"] for module in modules]
        expected = list(fast_commands)
        commands = [{key: module["attempts"][0][key] for key in ("argv", "cwd")} for module in modules]
        if (actual != expected[:len(actual)] or (row["status"] == "passed" and actual != expected)
                or row.get("core_commands") != commands):
            raise InputError("invalid_receipt_scope")
        return {"kind": "fast_core", "selected_suites": ordered, "module_counts": module_counts,
                "changed_gui": False, **{key: row[key] for key in CORE_LANE_FIELDS}}, totals

    # Legacy aggregate-only reports did not declare a lane. Failed runs may be
    # incomplete (for example, a failed preflight) and remain readable as failures.
    if ("core" in selected and row["status"] == "passed"
            and ("checks" in row or "core_lane" in row or "safety_guardrails" in row)):
        _validate_core_pass(row, totals["core"])

    changed_gui = changed is not None
    scope = {"kind": "full" if ordered == list(SUITES) and not changed_gui else "partial",
             "selected_suites": ordered, "module_counts": module_counts, "changed_gui": changed_gui}
    if "core_lane" in row:
        count = row.get("changed_path_count")
        if "core" not in selected or (count is not None and (type(count) is not int or count < 0)):
            raise InputError("invalid_receipt_scope")
        scope.update(core_lane=lane, changed_path_count=count)
    return scope, totals


def _receipt_last_test(modules):
    for module in modules:
        if module["suite"] == "core" and module["status"] == "timed_out":
            test = module["attempts"][-1].get("last_test")
            if isinstance(test, str) and len(test) <= 512 and test.isascii() and TEST_ID.fullmatch(test.encode("ascii")):
                return test
    return None


def _last_test(data, mid_line):
    lines = data.split(b"\n")
    for line in reversed(lines[int(mid_line):-1]):
        line = line.removesuffix(b"\r")
        if len(line) > 512:
            continue
        if TEST_ID.fullmatch(line):
            return line.decode("ascii")
        match = RUNNER_LINE.fullmatch(line)
        if match and (match["action"] == b"FINISH") == bool(match["finish"]):
            return (match["core"] or match["integration"] or match["gui"]).decode("ascii")
    return None


def required_suite_scope(suite):
    """The receipt coverage a slot running `suite` needs: that suite, complete (no --changed GUI filter)."""
    return {"suites": [suite], "complete": True}


def _valid_required_scope(scope):
    return (isinstance(scope, dict) and set(scope) == {"suites", "complete"} and type(scope["complete"]) is bool
            and isinstance(scope["suites"], list) and bool(scope["suites"])
            and all(suite in SUITES for suite in scope["suites"]) and len(set(scope["suites"])) == len(scope["suites"]))


def executed(counts):
    """Tests that actually ran in one suite's {ran, failed, skipped} totals: a skipped test is counted in ran but
    proves nothing, so an all-skipped suite executed none."""
    return counts["ran"] - counts["skipped"]


def passed_scenarios(data):
    """The suites and module names (verify.py's selected_suites and modules[].name) that one clean, passed receipt's
    bytes show ran and passed with tests that executed, sorted; [] for a dirty or failed receipt. Raises InputError
    for bytes that are not a valid receipt, like inspect_gate."""
    # Read the modules from the row that was validated, never from a second, unchecked parse of the bytes.
    row, status, scope, totals = _validated_receipt(data)
    if row["dirty"] or status != "passed":
        return []
    suites = {suite for suite, counts in totals.items() if not counts["failed"] and executed(counts) > 0}
    if scope["kind"] == "fast_core":
        suites.discard("core")
    modules = set()
    for module in row["modules"]:
        counts = _counts(module)
        if module["status"] == "passed" and not counts["failed"] and executed(counts) > 0:
            modules.add(module["name"])
    return sorted(suites | modules)


def scope_problem(suite_scope, totals, required, *, allow_fast_core=False):
    """Why a receipt's coverage cannot satisfy `required`, or None when it does. A required suite the receipt did not
    run is wrong_scope; a --changed GUI selection against a complete GUI requirement is focused_scope; a required
    suite with a failure is failed_tests and one in which no test executed (all skipped, or none ran) is zero_tests.
    Extra suites are fine: a complete CORE-only receipt satisfies a CORE-only requirement, and so does an all-suite
    receipt, even one whose GUI suite was a --changed selection (the filter narrows GUI only). Malformed totals for a
    required suite are invalid_receipt_scope, never an exception."""
    if not _valid_required_scope(required):
        return "invalid_required_scope"
    if isinstance(suite_scope, dict) and suite_scope.get("kind") == "fast_core" and not allow_fast_core:
        return "focused_scope"
    selected = suite_scope.get("selected_suites", []) if isinstance(suite_scope, dict) else []
    selected = selected if isinstance(selected, list) else []  # a string would match suites as substrings
    totals = totals if isinstance(totals, dict) else {}
    if any(suite not in selected or suite not in totals for suite in required["suites"]):
        return "wrong_scope"
    try:
        for suite in required["suites"]:
            _counts(totals[suite])
    except InputError:
        return "invalid_receipt_scope"
    if required["complete"] and "gui" in required["suites"] and suite_scope.get("changed_gui") is not False:
        return "focused_scope"
    for suite in required["suites"]:
        if totals[suite]["failed"]:
            return "failed_tests"
        if executed(totals[suite]) <= 0:
            return "zero_tests"
    return None
