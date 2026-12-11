"""Read Fleet Watch verification receipts and progress without changing either.

An accepted receipt is terminal, including a failed gate. An exact-head
mismatch wins over a dirty receipt. The suite scope is full only for a
receipt declaring all suites without a GUI change filter. With no receipt,
the latest complete runner line and file modification time indicate
freshness, not liveness.

gate_queue binds each passing receipt to what it tested with a versioned
<receipt>.gate.json sidecar: repo, PR, full PR head, tested base and merge,
slot, the suite scope that slot requires, and the SHA-256 of the receipt bytes
it inspected. check_bound_receipt (and --bound) re-reads both and rejects
stale, copied, edited, zero-test and wrong-scope evidence. A sidecar without
schema_version predates the binding: it stays readable as historical evidence
with legacy (limited) provenance. It corroborates only while
gate_queue.receipt_binding.accept_legacy is on (off by default) and a passed
queue run record for that receipt names the merge the receipt tested.
"""

import sys

sys.dont_write_bytecode = True

import argparse
from codecs import BOM_UTF8, BOM_UTF16_LE
import hashlib
import json
import math
import ntpath
import os
from pathlib import Path, PureWindowsPath
import re
import stat
import time


# Failed attempts include their diagnostics, which can span several MiB.
MAX_RECEIPT_BYTES = 16 * 1024 * 1024
MAX_PROGRESS_TAIL_BYTES = 64 * 1024
DEFAULT_MAX_STALE_S = 300.0
SHA = re.compile(r"(?:[0-9a-f]{40}|[0-9a-f]{64})", re.ASCII | re.IGNORECASE)
SUITES = ("core", "gui", "integration")
COUNT_KEYS = ("ran", "failed", "skipped")
FIXED_MODULES = {"core": "unittest discovery", "integration": "tests/test_integration.py"}
FULL_CORE = "full_core"
CORE_UNITTEST = ("python", "-I", "-B", "-X", "utf8", "-m", "unittest", "discover", "-s", "tests", "-p")
PRIVACY_CHECK = ("tests/test_oss_privacy_guard.py", ".", (*CORE_UNITTEST, "test_oss_privacy_guard.py"))
TAURI_COMMERCIAL_CHECK = ("tests/test_tauri_commercial_invariants.py", ".",
                          (*CORE_UNITTEST, "test_tauri_commercial_invariants.py"))
ANDROID_STATIC_CHECK = ("tests/test_android_static.py", ".", (*CORE_UNITTEST, "test_android_static.py"))
FAST_CORE_TESTS = ("vitest run", "cargo test", PRIVACY_CHECK[0], TAURI_COMMERCIAL_CHECK[0], ANDROID_STATIC_CHECK[0])
FAST_CORE_COMMANDS = {
    "fast_desktop": (
        ("npm ci", "desktop", ("npm", "ci", "--ignore-scripts", "--include=dev", "--no-audit", "--no-fund")),
        ("tsc --noEmit", "desktop", ("node", "node_modules/typescript/bin/tsc", "--noEmit")),
        ("vitest run", "desktop", ("node", "node_modules/vitest/vitest.mjs", "run", "--reporter=json", "--outputFile")),
        PRIVACY_CHECK,
        TAURI_COMMERCIAL_CHECK,
    ),
    "fast_rust": (
        ("cargo clippy", "rust", ("cargo", "clippy", "--workspace", "--locked", "--all-targets", "--", "-D", "warnings")),
        ("cargo test", "rust", ("cargo", "test", "--workspace", "--locked")),
        PRIVACY_CHECK,
    ),
    "fast_docs": (PRIVACY_CHECK, TAURI_COMMERCIAL_CHECK, ANDROID_STATIC_CHECK),
}
CORE_LANE_FIELDS = ("core_lane", "changed_path_count", "core_pr_base", "core_pr_head")
GUI_MODULE = re.compile(r"tests/gui/test_[^/\\\r\n]*\.py")
MODULE_STATUS = ("passed", "failed", "timed_out")
TEST_ID = re.compile(rb"(?:[A-Za-z_][A-Za-z0-9_]*\.)+test_[A-Za-z0-9_]+")
RUNNER_LINE = re.compile(
    rb"(?P<action>START|FINISH) (?:core (?P<core>unittest discovery)|"
    rb"integration tests[/\\](?P<integration>test_integration)\.py|"
    rb"gui tests[/\\]gui[/\\](?P<gui>test_[A-Za-z0-9_]+)\.py)"
    rb" attempt=[1-9][0-9]*(?P<finish> status=(?:passed|failed|timed_out) seconds=[0-9]+\.[0-9]+"
    rb" ran=[0-9]+ failed=[0-9]+ skipped=[0-9]+)?"
)

# The versioned gate sidecar that binds a receipt to the change and scope it tested.
SIDECAR_SUFFIX = ".gate.json"
SIDECAR_SCHEMA_VERSION = 1
MAX_SIDECAR_BYTES = 64 * 1024  # one inspect_gate result plus the identity; anything larger is not a sidecar
FULL_SHA = re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}", re.ASCII)
HEX = re.compile(r"[0-9a-f]+", re.ASCII)
DIGEST = re.compile(r"[0-9a-f]{64}", re.ASCII)
MIN_HEAD_PREFIX = 7  # the shortest abbreviated SHA an expectation may name
IDENTITY_KEYS = ("schema_version", "repo", "pr", "pr_head", "tested_base", "tested_merge", "slot",
                 "required_suite_scope", "receipt_sha256")
# gate_queue.receipt_binding: enabled writes and checks versioned sidecars; accept_legacy lets a sidecar written
# before the binding still corroborate (as legacy provenance) when a passed queue run record backs it. Legacy is
# off by default: a legacy sidecar binds no PR, base or receipt digest, so on its own it proves nothing.
# coach_strict holds Coach's receipt readers (tools/coach_loop.py) to authoritative evidence only: a finalized, bound
# sidecar for a passed queue run record, never legacy, whatever accept_legacy allows the audit.
BINDING_DEFAULTS = {"enabled": True, "accept_legacy": False, "coach_strict": True}


class InputError(Exception):
    """A bounded reason suitable for the JSON result."""


def clean_text(value):
    """Text safe to carry in a single record or command argument."""
    return isinstance(value, str) and all(char.isprintable() for char in value)


def positive_decimal(value):
    if not re.fullmatch(r"[0-9]+", value):
        raise ValueError("expected a positive decimal integer")
    number = int(value)
    if number <= 0:
        raise ValueError("expected a positive decimal integer")
    return number


def safe_path(value):
    if isinstance(value, Path):
        value = str(value)
    if not clean_text(value) or not value.strip():
        return False
    windows = PureWindowsPath(value)
    if windows.drive and not windows.is_absolute():
        return False
    if windows.drive.startswith(("\\\\?\\", "\\\\.\\")):
        return False
    if windows.drive and ":" in windows.drive and not re.fullmatch(r"[A-Za-z]:", windows.drive):
        return False
    return all(part == part.rstrip(" .") and ":" not in part and not _windows_reserved(part)
               for part in windows.parts if part != windows.anchor)


def _windows_reserved(part):
    if hasattr(ntpath, "isreserved"):
        return ntpath.isreserved(part)
    return PureWindowsPath(part).is_reserved()


def _valid_repo(value):
    return (isinstance(value, str) and bool(re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_.-]*/[A-Za-z0-9_.-]+", value))
            and all(part not in (".", "..") for part in value.split("/")))


def _valid_slot(value):
    return isinstance(value, str) and bool(re.fullmatch(r"[A-Za-z0-9_-]+", value))


def _valid_sha_prefix(value):
    return isinstance(value, str) and MIN_HEAD_PREFIX <= len(value) <= 64 and bool(HEX.fullmatch(value.lower()))


def _is_link(info):
    return stat.S_ISLNK(info.st_mode) or bool(
        getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
    )


def _plain_file(info):
    return stat.S_ISREG(info.st_mode) and not _is_link(info)


def _directory_chain(path):
    identities = []
    # Walk root to leaf and keep lexical components so a link before ".."
    # cannot be hidden by normalization.
    for ancestor in reversed(path.parents):
        info = ancestor.lstat()
        if _is_link(info) or not stat.S_ISDIR(info.st_mode):
            raise InputError("unsafe_file")
        identities.append((info.st_dev, info.st_ino))
    return identities


def _check_path(path, parents, opened):
    if _directory_chain(path) != parents:
        raise InputError("input_changed")
    current = path.lstat()
    if not _plain_file(current) or not os.path.samestat(opened, current):
        raise InputError("input_changed")


def _read_file(path, limit, *, tail=False):
    if not safe_path(path):
        raise InputError("unsafe_file")
    path = Path(path).absolute()
    parents = _directory_chain(path)
    before = path.lstat()
    if not _plain_file(before):
        raise InputError("unsafe_file")
    if not tail and before.st_size > limit:
        raise InputError("receipt_too_large")
    flags = os.O_RDONLY | getattr(os, "O_BINARY", 0)
    flags |= getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
    with os.fdopen(os.open(path, flags), "rb") as stream:
        opened = os.fstat(stream.fileno())
        if not _plain_file(opened) or not os.path.samestat(before, opened):
            raise InputError("input_changed")
        _check_path(path, parents, opened)
        if tail:
            prefix = stream.read(len(BOM_UTF8))
            utf16 = prefix.startswith(BOM_UTF16_LE)
            bom_size = len(BOM_UTF16_LE) if utf16 else len(BOM_UTF8) if prefix == BOM_UTF8 else 0
            offset = max(bom_size, opened.st_size - limit)
            newline = b"\n\x00" if utf16 else b"\n"
            if utf16:
                offset &= ~1  # Keep the tail on a UTF-16LE code-unit boundary.
            mid_line = False
            if offset > bom_size:
                stream.seek(offset - len(newline))
                mid_line = stream.read(len(newline)) != newline
            stream.seek(offset)
            data = stream.read(opened.st_size - offset)
            if utf16:
                # A writer can leave one byte of a code unit at EOF.
                data = data[:len(data) & ~1].decode("utf-16-le", errors="replace").encode("utf-8")
            result = (data, opened.st_mtime_ns, mid_line)
        else:
            if opened.st_size > limit:
                raise InputError("receipt_too_large")
            result = stream.read(limit + 1)
            if len(result) > limit:
                raise InputError("receipt_too_large")
        _check_path(path, parents, opened)
        return result


def _reject_constant(_value):
    raise ValueError("nonfinite number")


def _finite_float(value):
    number = float(value)
    if not math.isfinite(number):
        _reject_constant(value)
    return number


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate key")
        result[key] = value
    return result


def _strict_loads(data):
    """Receipt or sidecar bytes as JSON: UTF-8 with an optional BOM, unique keys, finite numbers only (NaN,
    Infinity and an overflowing 1e400 are refused). ValueError or RecursionError on anything else. A sidecar's
    receipt_sha256 is always of the raw bytes, BOM included."""
    return json.loads(data.decode("utf-8-sig"), parse_constant=_reject_constant,
                      parse_float=_finite_float, object_pairs_hook=_unique_object)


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


def read_failed_receipt(receipt_file, *, expect_merge=None):
    """Return checked bytes for negative evidence from a sidecar-less failed run, if available."""
    try:
        data = _read_file(receipt_file, MAX_RECEIPT_BYTES)
        path = Path(receipt_file)
        sidecar = path.with_name(path.name + SIDECAR_SUFFIX)
        row = _receipt_row(data)
        if row["status"] != "failed" or row["dirty"]:
            return None
        if expect_merge is not None and not sha_matches(row["head"].lower(), expect_merge):
            return None
        _suite_scope(row)
        _bytecode_failed(row)
        # lstat also detects dangling links and reparse points. Any sidecar precludes this fallback.
        try:
            sidecar.lstat()
        except FileNotFoundError:
            return data
    except (InputError, OSError, ValueError):
        return None
    return None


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

    if fast_commands:
        actual = [module["name"] for module in modules]
        expected = list(fast_commands)
        commands = [{key: module["attempts"][0][key] for key in ("argv", "cwd")} for module in modules]
        if (actual != expected[:len(actual)] or (row["status"] == "passed" and actual != expected)
                or row.get("core_commands") != commands):
            raise InputError("invalid_receipt_scope")
        return {"kind": "fast_core", "selected_suites": ordered, "module_counts": module_counts,
                "changed_gui": False, **{key: row[key] for key in CORE_LANE_FIELDS}}, totals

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


def _progress(path, now_ns):
    data, mtime, mid_line = _read_file(path, MAX_PROGRESS_TAIL_BYTES, tail=True)
    now = time.time_ns() if now_ns is None else now_ns
    if mtime < 0 or mtime > now:
        raise InputError("invalid_progress_mtime")
    return _last_test(data, mid_line), (now - mtime) / 1_000_000_000


def _positive(value):
    """value is a real, positive, finite number (not a bool, NaN, infinity or an integer too large for a float)."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return False
    try:
        return math.isfinite(float(value)) and value > 0
    except OverflowError:
        return False


def _result(status, *, last_test=None, progress_age_s=None, receipt_status=None,
            head=None, dirty=None, suite_scope=None, error=None):
    return dict(status=status, last_test=last_test, progress_age_s=progress_age_s,
                receipt_status=receipt_status, head=head, dirty=dirty, suite_scope=suite_scope, error=error)


def inspect_gate(*, progress_file=None, receipt_file=None, max_stale_s=DEFAULT_MAX_STALE_S,
                 expect_head=None, now_ns=None, include_suite_totals=False, include_digest=False):
    """Classify the supplied file snapshots, optionally including, for a complete receipt, suite totals and the
    SHA-256 of the exact receipt bytes classified (receipt_sha256).

    A staleness threshold that is not a positive finite number, or a clock (now_ns) that is not a non-negative
    whole number, is invalid_receipt (invalid_staleness_threshold / invalid_clock): a NaN threshold would
    otherwise make a stalled run read as running forever."""
    if not _positive(max_stale_s):
        return _result("invalid_receipt", error="invalid_staleness_threshold")
    if now_ns is not None and (type(now_ns) is not int or not 0 <= now_ns <= (1 << 63) - 1):
        return _result("invalid_receipt", error="invalid_clock")
    if expect_head is not None and (not isinstance(expect_head, str) or not SHA.fullmatch(expect_head)):
        return _result("invalid_receipt", error="invalid_expected_head")
    last_test, age, progress_error = None, None, None
    if progress_file is not None:
        try:
            last_test, age = _progress(progress_file, now_ns)
        except FileNotFoundError:
            progress_error = "progress_missing"
        except InputError as error:
            progress_error = error.args[0]
        except (OSError, ValueError):
            progress_error = "progress_unreadable"
    details = {"last_test": last_test, "progress_age_s": age}

    if receipt_file is not None:
        try:
            data = _read_file(receipt_file, MAX_RECEIPT_BYTES)
            head, dirty, receipt_status, scope, receipt_test, totals = _receipt(data, include_suite_totals=True)
        except FileNotFoundError:
            pass
        except InputError as error:
            return _result("invalid_receipt", **details, error=error.args[0])
        except (OSError, ValueError):
            return _result("invalid_receipt", **details, error="receipt_unreadable")
        else:
            details.update(head=head, dirty=dirty, receipt_status=receipt_status,
                           suite_scope=scope, last_test=receipt_test or last_test)
            if expect_head is not None and head != expect_head.lower():
                return _result("head_mismatch", **details, error="unexpected_head")
            if dirty:
                return _result("invalid_receipt", **details, error="dirty_receipt")
            result = _result("complete", **details)
            if include_suite_totals:
                result["suite_totals"] = totals
            if include_digest:
                result["receipt_sha256"] = receipt_digest(data)
            return result

    if progress_error and progress_error != "progress_missing":
        return _result("invalid_receipt", **details, error=progress_error)
    if last_test is None:
        return _result("missing_receipt", **details,
                       error="no_complete_progress" if age is not None else "receipt_missing")
    return _result("stalled" if age >= max_stale_s else "running", **details)


# ---------------------------------------------------------------- receipt binding

def receipt_digest(data):
    """The content digest a sidecar records for the receipt bytes it describes."""
    return hashlib.sha256(data).hexdigest()


def binding_options(gate_queue_config):
    """gate_queue.receipt_binding merged over BINDING_DEFAULTS; ValueError names a malformed setting."""
    if gate_queue_config is not None and not isinstance(gate_queue_config, dict):
        raise ValueError("workflow_rules.gate_queue must be an object")
    raw = (gate_queue_config or {}).get("receipt_binding", {})
    if not isinstance(raw, dict):
        raise ValueError("workflow_rules.gate_queue.receipt_binding must be an object")
    options = dict(BINDING_DEFAULTS)
    for key in BINDING_DEFAULTS:
        if key in raw:
            if type(raw[key]) is not bool:
                raise ValueError("workflow_rules.gate_queue.receipt_binding.%s must be true or false" % key)
            options[key] = raw[key]
    return options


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


def build_sidecar(inspected, *, repo, pr, pr_head, tested_base, tested_merge, slot, suite):
    """The versioned sidecar for a complete receipt inspected with include_digest. The legacy inspect_gate fields
    stay as they were, so older readers keep working, and the identity fields are added beside them."""
    doc = {key: value for key, value in inspected.items() if key not in ("suite_totals", "receipt_sha256")}
    doc.update(schema_version=SIDECAR_SCHEMA_VERSION, repo=repo, pr=pr, pr_head=pr_head.lower(),
               tested_base=tested_base.lower(), tested_merge=tested_merge.lower(), slot=slot,
               required_suite_scope=required_suite_scope(suite), receipt_sha256=inspected["receipt_sha256"])
    return doc


def _sidecar(path, input_digests=None):
    data = _read_file(path, MAX_SIDECAR_BYTES)
    if input_digests is not None:
        input_digests.append(receipt_digest(data))
    try:
        doc = _strict_loads(data)
    except (ValueError, RecursionError):
        raise InputError("invalid_sidecar") from None
    if not isinstance(doc, dict):
        raise InputError("invalid_sidecar")
    return doc


def _identity(doc):
    """The identity fields of a versioned sidecar; InputError for a malformed one or an unknown version."""
    version = doc.get("schema_version")
    if type(version) is not int or version < 1:
        raise InputError("invalid_sidecar")
    if version != SIDECAR_SCHEMA_VERSION:
        raise InputError("unsupported_sidecar_version")
    if (not _valid_repo(doc.get("repo"))
            or type(doc.get("pr")) is not int or doc["pr"] <= 0
            or any(not isinstance(doc.get(key), str) or not FULL_SHA.fullmatch(doc[key])
                   for key in ("pr_head", "tested_base", "tested_merge"))
            or not _valid_slot(doc.get("slot"))
            or not _valid_required_scope(doc.get("required_suite_scope"))
            or not isinstance(doc.get("receipt_sha256"), str) or not DIGEST.fullmatch(doc["receipt_sha256"])):
        raise InputError("invalid_sidecar")
    return {key: doc[key] for key in IDENTITY_KEYS}


def sha_matches(full, expected):
    """A full expected SHA must equal `full`; an abbreviated one (MIN_HEAD_PREFIX hex or more) must prefix it."""
    if not isinstance(full, str) or not _valid_sha_prefix(expected):
        return False
    expected = expected.lower()
    if FULL_SHA.fullmatch(expected):
        return full == expected
    return len(expected) >= MIN_HEAD_PREFIX and bool(HEX.fullmatch(expected)) and full.startswith(expected)


def _bound(ok, provenance=None, reason=None, identity=None, totals=None, suite_scope=None):
    return {"ok": ok, "provenance": provenance, "reason": reason, "identity": identity,
            "suite_totals": totals, "suite_scope": suite_scope}


def check_bound_receipt(receipt_file, *, sidecar_file=None, expect_repo=None, expect_pr=None, expect_head=None,
                        expect_base=None, expect_merge=None, expect_slot=None, slots=None, require_bound=False,
                        corroborated=False, binding=None, with_data=False, input_digests=None):
    """Whether a receipt and its gate sidecar are one clean, passing gate run of the expected change.

    The receipt is read once, so its classification and its digest come from the same bytes. ok needs a complete,
    clean, passed receipt and a sidecar that agrees (complete, passed, clean, no error, the same tested head). A
    versioned sidecar must also hold a valid identity whose receipt_sha256 matches, whose tested_merge is the
    receipt's head, whose required scope the receipt satisfies, and which matches every expect_* given (a moved PR
    head is head_moved, a moved base base_moved, another tested merge merge_moved). `slots` is the trusted slot ->
    suite mapping (rules["slots"]): when given, the scope a sidecar declares is not trusted on its own; the
    sidecar's slot must be a configured one (unknown_slot), its declared scope must be the one that slot requires
    (scope_mismatch), and the receipt is checked against that trusted scope. provenance is "bound" for a checked
    versioned sidecar and "legacy" for one written before the binding, or for any sidecar while binding
    (gate_queue.receipt_binding) is off. A legacy sidecar binds no merge of its own, so expect_merge is checked
    against the receipt's head (merge_moved). While binding is on, a legacy sidecar is ok only when accept_legacy is
    on (legacy_sidecar) and corroborated says a passed queue run record wrote this receipt and expect_merge carries
    that record's merge (legacy_uncorroborated); one with no schema_version that still carries binding fields is
    invalid_sidecar, never legacy. require_bound (the queue recorded that it wrote a versioned sidecar for this run)
    refuses a legacy sidecar whatever accept_legacy says, so a deleted or downgraded sidecar never passes as history;
    it has no effect while binding is off. reason names
    the first problem. with_data adds an accepted receipt's checked bytes as receipt_data, so a caller derives its
    digest and contents from what was checked without a second read. input_digests, when supplied, receives
    the SHA-256 of each successfully read input, in receipt then sidecar order."""
    if ((expect_repo is not None and not _valid_repo(expect_repo))
            or (expect_pr is not None and (type(expect_pr) is not int or expect_pr <= 0))
            or (expect_slot is not None and not _valid_slot(expect_slot))
            or any(sha is not None and not _valid_sha_prefix(sha) for sha in (expect_head, expect_base, expect_merge))
            or type(require_bound) is not bool or type(corroborated) is not bool or type(with_data) is not bool):
        return _bound(False, reason="invalid_expectations")
    try:
        options = binding_options({"receipt_binding": binding} if binding is not None else None)
    except ValueError:
        return _bound(False, reason="invalid_binding")
    if not safe_path(receipt_file) or (sidecar_file is not None and not safe_path(sidecar_file)):
        return _bound(False, reason="unsafe_file")
    receipt_file = Path(receipt_file)
    digest = None
    try:
        data = _read_file(receipt_file, MAX_RECEIPT_BYTES)
        if input_digests is not None:
            digest = receipt_digest(data)
            input_digests.append(digest)
        head, dirty, status, scope, _last, totals = _receipt(data, include_suite_totals=True)
    except FileNotFoundError:
        return _bound(False, reason="receipt_missing")
    except InputError as error:
        return _bound(False, reason=error.args[0])
    except (OSError, ValueError):
        return _bound(False, reason="receipt_unreadable")
    seen = dict(totals=totals, suite_scope=scope)

    def accepted(provenance, identity=None):
        result = _bound(True, provenance, identity=identity, **seen)
        if with_data:  # the exact bytes checked, so a caller never reads the file again (not a CLI output)
            result["receipt_data"] = data
        return result

    if dirty:
        return _bound(False, reason="dirty_receipt", **seen)
    if status != "passed":
        return _bound(False, reason="receipt_not_passed", **seen)
    sidecar_file = Path(sidecar_file) if sidecar_file is not None else receipt_file.with_name(
        receipt_file.name + SIDECAR_SUFFIX)
    try:
        doc = _sidecar(sidecar_file, input_digests)
    except FileNotFoundError:
        return _bound(False, reason="sidecar_missing", **seen)
    except InputError as error:
        return _bound(False, reason="sidecar_too_large" if error.args[0] == "receipt_too_large" else error.args[0],
                      **seen)
    except (OSError, ValueError):
        return _bound(False, reason="sidecar_unreadable", **seen)
    # The legacy verdict fields every sidecar carries, which older readers rely on.
    if (doc.get("status") != "complete" or doc.get("receipt_status") != "passed" or doc.get("dirty") is not False
            or doc.get("error") is not None or not isinstance(doc.get("head"), str) or doc["head"].lower() != head):
        return _bound(False, reason="sidecar_mismatch", **seen)
    if "schema_version" not in doc or not options["enabled"]:
        if scope["kind"] == "fast_core":
            return _bound(False, "legacy", "focused_scope", **seen)
        if options["enabled"] and any(key in doc for key in IDENTITY_KEYS):
            return _bound(False, reason="invalid_sidecar", **seen)  # binding fields with the version stripped
        if options["enabled"] and (require_bound or not options["accept_legacy"]):
            return _bound(False, "legacy", "legacy_sidecar", **seen)
        if expect_merge is not None and not sha_matches(head, expect_merge):
            return _bound(False, "legacy", "merge_moved", **seen)  # the receipt's head is the merge it tested
        if options["enabled"] and not (corroborated and expect_merge is not None):
            return _bound(False, "legacy", "legacy_uncorroborated", **seen)
        return accepted("legacy")
    try:
        identity = _identity(doc)
    except InputError as error:
        return _bound(False, reason=error.args[0], **seen)

    def refuse(reason):
        return _bound(False, "bound", reason, identity, **seen)

    if digest is None:
        digest = receipt_digest(data)
    if identity["receipt_sha256"] != digest:
        return refuse("receipt_digest_mismatch")
    if identity["tested_merge"] != head:
        return refuse("merge_mismatch")
    required = identity["required_suite_scope"]
    if slots is not None:
        suite = slots.get(identity["slot"]) if isinstance(slots, dict) else None
        if suite not in SUITES:
            return refuse("unknown_slot")
        required = required_suite_scope(suite)
        if identity["required_suite_scope"] != required:
            return refuse("scope_mismatch")
    if expect_slot is not None and identity["slot"] != expect_slot:
        return refuse("slot_mismatch")
    fast_core = scope["kind"] == "fast_core"
    if fast_core and (doc.get("suite_scope") != scope or scope["core_pr_base"] != identity["tested_base"]
                      or scope["core_pr_head"] != identity["pr_head"]):
        return refuse("scope_mismatch")
    problem = scope_problem(scope, totals, required, allow_fast_core=fast_core)
    if problem:
        return refuse(problem)
    if expect_repo is not None and identity["repo"].casefold() != expect_repo.casefold():
        return refuse("repo_mismatch")
    if expect_pr is not None and identity["pr"] != expect_pr:
        return refuse("pr_mismatch")
    if expect_head is not None and not sha_matches(identity["pr_head"], expect_head):
        return refuse("head_moved")
    if expect_base is not None and not sha_matches(identity["tested_base"], expect_base):
        return refuse("base_moved")
    if expect_merge is not None and not sha_matches(identity["tested_merge"], expect_merge):
        return refuse("merge_moved")
    return accepted("bound", identity)


def _print_result(result):
    print(json.dumps(result, separators=(",", ":"), allow_nan=False))


class _Parser(argparse.ArgumentParser):
    def error(self, _message):
        _print_result(_result("invalid_receipt", error="invalid_cli_args"))
        raise SystemExit(2)


def main(argv=None):
    parser = _Parser(
        description=__doc__, allow_abbrev=False,
        epilog='Exit 0 means running or complete. Exit 1 covers other statuses. '
               'Exit 2 means invalid arguments. For complete results, receipt_status is '
               '"passed" or "failed". Inspect receipt_status to tell whether the gate passed.',
    )
    parser.add_argument("--progress-file")
    parser.add_argument("--receipt-file")
    parser.add_argument("--max-stale-s")
    parser.add_argument("--expect-head", metavar="SHA")
    bound = parser.add_argument_group(
        "binding", "--bound checks --receipt-file against its versioned gate sidecar instead and prints "
                   "{ok, provenance, reason, identity, ...}; exit 0 only when ok.")
    bound.add_argument("--bound", action="store_true")
    bound.add_argument("--sidecar-file")
    bound.add_argument("--expect-repo")
    bound.add_argument("--expect-pr", type=positive_decimal)
    bound.add_argument("--expect-pr-head", metavar="SHA")
    bound.add_argument("--expect-base", metavar="SHA")
    bound.add_argument("--expect-merge", metavar="SHA", help="the merge commit the run tested")
    bound.add_argument("--expect-slot")
    bound.add_argument("--expect-suite", choices=SUITES,
                       help="with --expect-slot: the suite that slot runs (rules slots); the sidecar's declared scope "
                            "must be that suite's and the receipt is checked against it")
    bound.add_argument("--no-legacy", action="store_true",
                       help="a sidecar from before the binding is legacy_sidecar (without this flag it is "
                            "legacy_uncorroborated: --bound has no queue run record to corroborate it)")
    args = parser.parse_args(argv)
    if any(path is not None and not safe_path(path) for path in
           (args.progress_file, args.receipt_file, args.sidecar_file)):
        parser.error("unsafe file path")
    binding_args = ("sidecar_file", "expect_repo", "expect_pr", "expect_pr_head", "expect_base", "expect_merge",
                    "expect_slot", "expect_suite", "no_legacy")
    if args.bound:
        if (args.receipt_file is None or args.progress_file is not None or args.expect_head is not None
                or args.max_stale_s is not None):
            parser.error("--bound takes --receipt-file and no progress or --expect-head")
        for sha in (args.expect_pr_head, args.expect_base, args.expect_merge):
            if sha is not None and not _valid_sha_prefix(sha):
                parser.error("expected a SHA")
        if ((args.expect_repo is not None and not _valid_repo(args.expect_repo))
                or (args.expect_slot is not None and not _valid_slot(args.expect_slot))):
            parser.error("invalid repository or slot")
        if args.expect_suite is not None and args.expect_slot is None:
            parser.error("--expect-suite needs --expect-slot")
        result = check_bound_receipt(
            args.receipt_file, sidecar_file=args.sidecar_file, expect_repo=args.expect_repo,
            expect_pr=args.expect_pr, expect_head=args.expect_pr_head, expect_base=args.expect_base,
            expect_merge=args.expect_merge, expect_slot=args.expect_slot,
            slots=None if args.expect_suite is None else {args.expect_slot: args.expect_suite},
            binding={"accept_legacy": not args.no_legacy})
        _print_result(result)
        return 0 if result["ok"] else 1
    if any(getattr(args, name) not in (None, False) for name in binding_args):
        parser.error("binding options need --bound")
    for name in ("bound", *binding_args):
        delattr(args, name)
    if args.progress_file is None and args.receipt_file is None:
        parser.error("provide a file")
    if args.max_stale_s is None:
        args.max_stale_s = DEFAULT_MAX_STALE_S
    else:
        try:
            if "_" in args.max_stale_s or not args.max_stale_s.isascii() or not clean_text(args.max_stale_s):
                raise ValueError
            args.max_stale_s = float(args.max_stale_s)
        except ValueError:
            parser.error("invalid staleness threshold")
    if not _positive(args.max_stale_s):
        parser.error("invalid staleness threshold")
    if args.expect_head is not None and not SHA.fullmatch(args.expect_head):
        parser.error("expected a full SHA")
    result = inspect_gate(**vars(args))
    _print_result(result)
    return 0 if result["status"] in ("complete", "running") else 1


if __name__ == "__main__":
    raise SystemExit(main())
