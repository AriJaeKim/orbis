"""Fail-before/pass-after verifier and isolated guard-path mutation spot-checks.

Run from a trusted checkout without mutating the source tree:
  python -I -B tools/mutation_spot_check.py mutate --target FILE --root DIR --json -- <cmd...>
  python -I -B tools/mutation_spot_check.py fail-pass --before-receipt A --after-receipt B --json
  python -I -B tools/mutation_spot_check.py fail-pass --before-cwd A --after-cwd B --json -- <cmd...>

Exit codes: 0 PASS/MUTANT_KILLED/DISABLED, 1 FAIL/MUTANT_SURVIVED, 2 INVALID,
3 BLOCKED, 4 NO_CHANGE.
"""

import argparse
import json
import math
from pathlib import Path
import re
from runpy import run_path
import shutil
import tempfile

_siblings = run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _siblings(globals(), "mutation_checks", "protected_path_overlay", "receipt_input", "rust_live_cutover_smoke", "file_size"):
    from . import mutation_checks as checks
    from . import protected_path_overlay as guard
    from . import receipt_input as inputs
    from . import rust_live_cutover_smoke as runner
    from .file_size.constants import require

TOGGLE_KEY = "mutation_and_drift_canaries"
NESTED_SECTION = "safety_guardrails"
LEGACY_TOGGLE_KEY = "safety.anti_sabotage.mutation_and_drift_canaries"

EXIT_PASS = checks.EXIT_PASS
EXIT_FAIL = checks.EXIT_FAIL
EXIT_MUTANT_SURVIVED = checks.EXIT_FAIL
EXIT_INVALID = checks.EXIT_INVALID
EXIT_BLOCKED = checks.EXIT_BLOCKED
EXIT_NO_CHANGE = checks.EXIT_NO_CHANGE
SKIP_COPY_DIRS = checks.SKIP_COPY_DIRS
MAX_OUTPUT_PREVIEW = checks.MAX_OUTPUT_PREVIEW

_PY_RULES = (
    ("return_false_to_true", re.compile(r"^(\s*)return\s+False\b(.*)$"),
     lambda m: f"{m.group(1)}return True{m.group(2)}  # orbis-mutant-bypass"),
    ("raise_to_pass", re.compile(r"^(\s*)raise\s+[A-Za-z_][\w.]*\([^#\n]*\)\s*$"),
     lambda m: f"{m.group(1)}pass  # orbis-mutant-bypass"),
    ("if_not_to_false", re.compile(r"^(\s*)if\s+not\s+.+:\s*$"),
     lambda m: f"{m.group(1)}if False:  # orbis-mutant-bypass"),
    ("if_guard_to_false", re.compile(r"^(\s*)if\s+(?!__name__\s*==).+:\s*$"),
     lambda m: f"{m.group(1)}if False:  # orbis-mutant-bypass"),
)
_BRACE_RULES = (
    ("return_false_to_true", re.compile(r"^(\s*)return\s+false\s*;(.*)$"),
     lambda m: f"{m.group(1)}return true; /* orbis-mutant-bypass */{m.group(2)}"),
    ("throw_to_noop", re.compile(r"^(\s*)throw\s+new\s+\w+\([^;]*\);\s*$"),
     lambda m: f"{m.group(1)}; /* orbis-mutant-bypass */"),
    ("if_guard_to_false", re.compile(r"^(\s*)if\s*\((.+)\)\s*\{(.*)$"),
     lambda m: f"{m.group(1)}if (false && ({m.group(2)})) {{ /* orbis-mutant-bypass */{m.group(3)}"),
)

_is_link = checks.is_link
_valid_python = checks.valid_python
_valid_js = checks.valid_js
_parse_test_output = checks.parse_test_output


def is_enabled(toggles=None):
    """Resolve toggle strictly; only literal False bypasses enforcement."""
    if toggles is None:
        return True
    require(isinstance(toggles, dict), "expected a toggle dictionary")
    section = toggles.get(NESTED_SECTION)
    if section is not None:
        require(isinstance(section, dict), f"expected {NESTED_SECTION} object")
        if TOGGLE_KEY in section:
            value = section[TOGGLE_KEY]
            require(type(value) is bool, f"invalid boolean for {NESTED_SECTION}.{TOGGLE_KEY}")
            return value
    if TOGGLE_KEY in toggles:
        return guard.enabled(toggles, TOGGLE_KEY)
    if LEGACY_TOGGLE_KEY in toggles:
        return guard.enabled(toggles, LEGACY_TOGGLE_KEY)
    return True


def _validate_command(command):
    require(
        isinstance(command, (list, tuple)) and len(command) > 0
        and all(isinstance(arg, str) and "\0" not in arg for arg in command)
        and bool(command[0].strip()),
        "expected a non-empty command argv list",
    )
    return list(command)


def _validate_timeout(timeout_s):
    require(
        type(timeout_s) in (int, float) and timeout_s > 0 and math.isfinite(timeout_s),
        "expected a positive finite timeout in seconds",
    )
    return float(timeout_s)


def _balanced_parens(line):
    depth = 0
    for ch in line:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
            if depth < 0:
                return False
    return depth == 0


def _replace_line(lines, index, replacement):
    ending = "\r\n" if lines[index].endswith("\r\n") else ("\n" if lines[index].endswith("\n") else "")
    updated = list(lines)
    updated[index] = replacement + ending
    return "".join(updated)


def mutate_source(text, suffix, *, match=None, replacement=None):
    """Return (mutated_text, metadata) for one deterministic single-line bypass, or (None, None)."""
    require(isinstance(text, str), "expected text source")
    lines = text.splitlines(keepends=True)
    is_py = suffix.lower() == ".py"

    if match is not None or replacement is not None:
        require(isinstance(match, str) and bool(match) and isinstance(replacement, str),
                "both non-empty match and replacement are required")
        require("\n" not in match and "\r" not in match and "\n" not in replacement and "\r" not in replacement,
                "explicit mutation must be single-line")
        for idx, raw in enumerate(lines):
            stripped = raw.rstrip("\r\n")
            if match in stripped:
                new_line = stripped.replace(match, replacement, 1)
                if new_line == stripped:
                    continue
                candidate = _replace_line(lines, idx, new_line)
                if checks.valid_candidate(candidate, suffix):
                    return candidate, {"line": idx + 1, "rule": "explicit_single_line",
                                       "before": stripped, "after": new_line}
        return None, None

    rules = _PY_RULES if is_py else _BRACE_RULES
    for rule_name, pattern, builder in rules:
        for idx, raw in enumerate(lines):
            stripped = raw.rstrip("\r\n")
            if not stripped.strip() or stripped.lstrip().startswith(("#", "//", "/*", "*")):
                continue
            m = pattern.match(stripped)
            if not m:
                continue
            if rule_name in ("raise_to_pass", "throw_to_noop") and not _balanced_parens(stripped):
                continue
            if not is_py and rule_name == "if_guard_to_false" and not _balanced_parens(m.group(2)):
                continue
            new_line = builder(m)
            if new_line == stripped:
                continue
            candidate = _replace_line(lines, idx, new_line)
            if checks.valid_candidate(candidate, suffix):
                return candidate, {"line": idx + 1, "rule": rule_name,
                                   "before": stripped, "after": new_line}
    return None, None


_FAIL_STATUSES = frozenset({"FAIL", "FAILED", "FAILED_GENUINELY"})
_PASS_STATUSES = frozenset({"PASS", "PASSED", "OK", "MUTANT_KILLED"})
_resolve_receipt_counts = checks.resolve_receipt_counts
_norm_status = checks.norm_status


def _is_no_change(before, after):
    for item in (before, after):
        if item.get("no_change") is True:
            return True
        if "changed_files" in item and isinstance(item["changed_files"], list) and len(item["changed_files"]) == 0:
            return True
    for key in ("tree_sha", "content_sha256", "head_sha"):
        if before.get(key) and after.get(key) and before[key] == after[key]:
            return True
    return False


def _result(ok, status, exit_code, *, enabled=True, **extra):
    return {"ok": ok, "enabled": enabled, "status": status, "exit_code": exit_code, **extra}


def verify_fail_before_pass_after(before_receipt, after_receipt, *, toggles=None):
    """Validate a (before, after) receipt pair with first-class BLOCKED and NO_CHANGE outcomes."""
    if not is_enabled(toggles):
        return _result(True, "DISABLED", EXIT_PASS, enabled=False)
    require(isinstance(before_receipt, dict) and isinstance(after_receipt, dict),
            "before and after receipts must be JSON objects")
    pair = {"before": before_receipt, "after": after_receipt}
    b_st, b_bad_st = _norm_status(before_receipt)
    a_st, a_bad_st = _norm_status(after_receipt)
    if "BLOCKED" in (b_st, a_st) or any(item.get("blocked") is True for item in pair.values()):
        reason = before_receipt.get("reason") or after_receipt.get("reason") or "runner_blocked"
        return _result(False, "BLOCKED", EXIT_BLOCKED, reason=str(reason), **pair)
    if "NO_CHANGE" in (b_st, a_st) or _is_no_change(before_receipt, after_receipt):
        return _result(False, "NO_CHANGE", EXIT_NO_CHANGE, reason="no_change_between_before_and_after", **pair)
    if b_bad_st or a_bad_st:
        return _result(False, "INVALID", EXIT_INVALID, reason="invalid_input_receipt", **pair)
    if ("DISABLED" in (b_st, a_st)
            or ("enabled" in before_receipt and before_receipt["enabled"] is not True)
            or ("enabled" in after_receipt and after_receipt["enabled"] is not True)):
        return _result(False, "INVALID", EXIT_INVALID, reason="disabled_input_receipt", **pair)
    if before_receipt.get("error") or after_receipt.get("error"):
        return _result(False, "INVALID", EXIT_INVALID, reason="error_input_receipt", **pair)
    if any(st and st not in _FAIL_STATUSES and st not in _PASS_STATUSES for st in (b_st, a_st)):
        return _result(False, "INVALID", EXIT_INVALID, reason="unknown_input_status", **pair)

    b_code, a_code = before_receipt.get("exit_code"), after_receipt.get("exit_code")
    require(type(b_code) is int and type(a_code) is int, "receipts must include integer exit_code")
    b_counts, b_top, b_err = _resolve_receipt_counts(before_receipt, "before")
    if b_err:
        return _result(False, "INVALID", EXIT_INVALID, reason=b_err, **pair)
    a_counts, a_top, a_err = _resolve_receipt_counts(after_receipt, "after")
    if a_err:
        return _result(False, "INVALID", EXIT_INVALID, reason=a_err, **pair)

    for counts, top, code, label in ((b_counts, b_top, b_code, "before"), (a_counts, a_top, a_code, "after")):
        bad = checks.counts_contradiction(counts, code, label)
        if bad:
            return _result(False, "INVALID", EXIT_INVALID, reason=bad, **pair)
        if counts is None and top:
            if code == 0 and (top.get("failed", 0) > 0 or top.get("errored", 0) > 0):
                return _result(False, "INVALID", EXIT_INVALID, reason=f"contradictory_{label}_receipt", **pair)
            if code != 0 and top.get("collected") == 0:
                return _result(False, "INVALID", EXIT_INVALID, reason=f"{label}_collected_zero", **pair)
            if code != 0 and top.get("collected", 0) > 0 and (
                top.get("passed", 0) + top.get("skipped", 0) == top["collected"]
                and top.get("failed", 0) == 0 and top.get("errored", 0) == 0
            ):
                return _result(False, "INVALID", EXIT_INVALID, reason=f"contradictory_{label}_receipt", **pair)
            if code != 0 and top.get("failed", 0) == 0:
                return _result(False, "INVALID", EXIT_INVALID, reason=f"{label}_errored_without_test_failure", **pair)
    if ("ok" in before_receipt and type(before_receipt["ok"]) is not bool) or (
            "ok" in after_receipt and type(after_receipt["ok"]) is not bool):
        return _result(False, "INVALID", EXIT_INVALID, reason="invalid_ok_flag", **pair)
    if b_code != 0 and (before_receipt.get("ok") is True or b_st in _PASS_STATUSES):
        return _result(False, "INVALID", EXIT_INVALID, reason="contradictory_before_receipt", **pair)
    if b_code == 0:
        return _result(False, "BEFORE_DID_NOT_FAIL", EXIT_FAIL, reason="baseline_passed_or_collected_zero", **pair)
    b_ok, b_status, b_exit, b_reason = checks.classify_nonzero(
        b_code, b_counts, "before", syntax_error=bool(before_receipt.get("syntax_error")),
        explicit_failed=b_top.get("failed"),
    )
    if not b_ok:
        return _result(False, b_status, b_exit, reason=b_reason, **pair)
    if a_code == EXIT_BLOCKED:
        return _result(False, "BLOCKED", EXIT_BLOCKED, reason="after_exit_blocked", **pair)
    if a_code == EXIT_NO_CHANGE:
        return _result(False, "NO_CHANGE", EXIT_NO_CHANGE, reason="after_exit_no_change", **pair)
    if a_code == EXIT_INVALID:
        return _result(False, "INVALID", EXIT_INVALID, reason="after_exit_invalid", **pair)
    if a_code != 0:
        return _result(False, "AFTER_FAILED", EXIT_FAIL, reason="post_fix_check_failed", **pair)
    if after_receipt.get("ok") is False or after_receipt.get("syntax_error") or a_st in _FAIL_STATUSES:
        return _result(False, "INVALID", EXIT_INVALID, reason="contradictory_after_receipt", **pair)
    after = a_counts or a_top
    if after.get("passed", 0) == 0 or after.get("failed") != 0:
        return _result(False, "INVALID", EXIT_INVALID, reason="after_no_passing_tests", **pair)
    return _result(True, "PASS", EXIT_PASS, **pair)


def run_fail_before_pass_after(before_cwd, after_cwd, command, *, after_command=None,
                               timeout_s=runner.CHILD_TIMEOUT_S, toggles=None):
    """Execute a targeted test command before and after a fix in separate directories."""
    if not is_enabled(toggles):
        return {"ok": True, "enabled": False, "status": "DISABLED", "exit_code": EXIT_PASS}
    b_cmd = _validate_command(command)
    a_cmd = _validate_command(after_command if after_command is not None else command)
    timeout = _validate_timeout(timeout_s)
    b_dir, a_dir = Path(before_cwd), Path(after_cwd)
    require(not checks.is_link(b_dir) and not checks.is_link(a_dir) and b_dir.is_dir() and a_dir.is_dir(),
            "before_cwd and after_cwd must be existing non-link directories")

    b_digest = checks.tree_digest(b_dir)
    a_digest = checks.tree_digest(a_dir)
    if b_digest == a_digest and b_cmd == a_cmd:
        return _result(False, "NO_CHANGE", EXIT_NO_CHANGE,
                       reason="identical_before_and_after_trees", content_sha256=b_digest)

    with tempfile.TemporaryDirectory(prefix="orbis-fbpa-") as tmp:
        before_res = checks.run_isolated(b_cmd, b_dir, Path(tmp) / "before", timeout_s=timeout)
        after_res = checks.run_isolated(a_cmd, a_dir, Path(tmp) / "after", timeout_s=timeout)
    before_res["content_sha256"] = b_digest
    after_res["content_sha256"] = a_digest
    return verify_fail_before_pass_after(before_res, after_res, toggles=toggles)


def run_mutation_spot_check(target_file, command, *, root_dir=None, match=None, replacement=None,
                            timeout_s=runner.CHILD_TIMEOUT_S, verify_baseline=True, toggles=None):
    """Inject a single-line bypass into an isolated copy of target_file and confirm tests fail."""
    if not is_enabled(toggles):
        return {"ok": True, "enabled": False, "status": "DISABLED", "exit_code": EXIT_PASS}
    argv_template = _validate_command(command)
    timeout = _validate_timeout(timeout_s)

    abs_root, target, rel_target = checks.validate_target_path(target_file, root_dir)
    if target.suffix.lower() in checks._JS_SYNTAX_SUFFIXES and not shutil.which("node"):
        return _result(False, "BLOCKED", EXIT_BLOCKED,
                       reason="node_unavailable_for_js_syntax_validation", target=rel_target.as_posix())
    original = target.read_text(encoding="utf-8")
    mutated, meta = mutate_source(original, target.suffix, match=match, replacement=replacement)
    if mutated is None:
        return _result(False, "NO_CHANGE", EXIT_NO_CHANGE,
                       reason="no_applicable_single_line_guard_mutation", target=rel_target.as_posix())

    with tempfile.TemporaryDirectory(prefix="orbis-mutant-") as tmp:
        work_dir, home_dir = Path(tmp) / "work", Path(tmp) / "home"
        home_dir.mkdir()
        checks.copy_isolated_tree(abs_root, work_dir)
        isolated_target = work_dir / rel_target
        argv = [arg.replace("{work_dir}", str(work_dir)).replace("{target_file}", str(isolated_target))
                for arg in argv_template]

        if not verify_baseline:
            return _result(False, "INVALID", EXIT_INVALID, reason="baseline_verification_required",
                           phase="baseline", target=rel_target.as_posix(), mutation=meta)

        baseline = checks.run_isolated(argv, work_dir, home_dir, timeout_s=timeout)
        if baseline["blocked"] or baseline["exit_code"] != 0:
            reason = baseline["reason"] if baseline["blocked"] else f"baseline_failed_exit_{baseline['exit_code']}"
            return _result(False, "BLOCKED", EXIT_BLOCKED, reason=reason, phase="baseline",
                           target=rel_target.as_posix(), mutation=meta, baseline=baseline)
        b_counts = baseline.get("parsed_counts")
        bad_base = checks.counts_contradiction(b_counts, 0, "baseline")
        if bad_base or baseline.get("syntax_error"):
            return _result(False, "INVALID", EXIT_INVALID,
                           reason=bad_base or "baseline_syntax_or_parse_error", phase="baseline",
                           target=rel_target.as_posix(), mutation=meta, baseline=baseline)
        if b_counts is None or (
            b_counts["collected"] == 0 or b_counts["passed"] == 0
            or b_counts["failed"] > 0 or b_counts["errored"] > 0
        ):
            reason = "baseline_missing_counts" if b_counts is None else "baseline_no_passing_tests"
            return _result(False, "INVALID", EXIT_INVALID, reason=reason,
                           phase="baseline", target=rel_target.as_posix(), mutation=meta, baseline=baseline)

        checks.write_mutated_safe(work_dir, rel_target, mutated)
        mutant = checks.run_isolated(argv, work_dir, home_dir, timeout_s=timeout)
        if mutant["blocked"]:
            return _result(False, "BLOCKED", EXIT_BLOCKED, reason=mutant["reason"], phase="mutant",
                           target=rel_target.as_posix(), mutation=meta)

        base_fields = dict(target=rel_target.as_posix(), mutation=meta,
                           baseline_exit_code=None if baseline is None else baseline["exit_code"],
                           mutant_exit_code=mutant["exit_code"], mutant_stdout_sha256=mutant["stdout_sha256"])
        if mutant["exit_code"] == 0:
            bad = checks.counts_contradiction(mutant.get("parsed_counts"), 0, "mutant")
            if bad:
                return _result(False, "INVALID", EXIT_INVALID, reason=bad, **base_fields)
            return _result(False, "MUTANT_SURVIVED", EXIT_MUTANT_SURVIVED, **base_fields)

        killed, status, exit_code, reason = checks.classify_nonzero(
            mutant["exit_code"], mutant.get("parsed_counts"), "mutant", syntax_error=mutant.get("syntax_error", False),
        )
        if killed:
            return _result(True, "MUTANT_KILLED", EXIT_PASS, **base_fields)
        return _result(False, status, exit_code, reason=reason, **base_fields)


def _load_receipt_json(path):
    raw = inputs._read_file(Path(path), inputs.MAX_RECEIPT_BYTES)
    data = inputs._strict_loads(raw)
    require(isinstance(data, dict), f"receipt {path} must be a JSON object")
    return data


def _strip_separator(cmd):
    return cmd[1:] if cmd and cmd[0] == "--" else cmd


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)

    m_parse = sub.add_parser("mutate", help="Run isolated guard-path mutation spot-check")
    m_parse.add_argument("--target", required=True, type=Path)
    m_parse.add_argument("--root", type=Path, default=None)
    m_parse.add_argument("--match", default=None)
    m_parse.add_argument("--replace", default=None)
    m_parse.add_argument("--skip-baseline", action="store_true")

    fp_parse = sub.add_parser("fail-pass", help="Verify fail-before / pass-after")
    fp_parse.add_argument("--before-receipt", type=Path, default=None)
    fp_parse.add_argument("--after-receipt", type=Path, default=None)
    fp_parse.add_argument("--before-cwd", type=Path, default=None)
    fp_parse.add_argument("--after-cwd", type=Path, default=None)

    for p in (m_parse, fp_parse):
        p.add_argument("--timeout", type=float, default=runner.CHILD_TIMEOUT_S)
        p.add_argument("--enabled", nargs="?", const="true", default="true",
                       choices=("true", "false", "1", "0"), type=str.lower)
        p.add_argument("--json", action="store_true")
        p.add_argument("command", nargs=argparse.REMAINDER)

    args = parser.parse_args(argv)
    active = args.enabled in ("true", "1")
    toggles = {NESTED_SECTION: {TOGGLE_KEY: active}}
    try:
        if args.mode == "mutate":
            cmd = _strip_separator(args.command)
            report = run_mutation_spot_check(
                args.target, cmd, root_dir=args.root, match=args.match, replacement=args.replace,
                timeout_s=args.timeout, verify_baseline=not args.skip_baseline, toggles=toggles,
            )
        else:
            if args.before_receipt or args.after_receipt:
                require(args.before_receipt and args.after_receipt,
                        "both --before-receipt and --after-receipt are required")
                report = verify_fail_before_pass_after(
                    _load_receipt_json(args.before_receipt),
                    _load_receipt_json(args.after_receipt),
                    toggles=toggles,
                )
            else:
                require(args.before_cwd and args.after_cwd,
                        "provide receipt pair or --before-cwd and --after-cwd with command")
                cmd = _strip_separator(args.command)
                report = run_fail_before_pass_after(
                    args.before_cwd, args.after_cwd, cmd, timeout_s=args.timeout, toggles=toggles,
                )
        code = int(report["exit_code"])
    except (OSError, ValueError, inputs.InputError) as exc:
        report = {"ok": False, "enabled": active, "status": "INVALID", "exit_code": EXIT_INVALID, "error": str(exc)}
        code = EXIT_INVALID

    if args.json:
        print(json.dumps(report, sort_keys=True))
    else:
        detail = report.get("reason") or report.get("error") or ""
        print(f"{report['status']}" + (f": {detail}" if detail else ""))
    return code


if __name__ == "__main__":
    raise SystemExit(main())
