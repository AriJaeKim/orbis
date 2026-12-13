"""Receipt format constants, safe file reads and strict JSON decoding."""
from codecs import BOM_UTF8, BOM_UTF16_LE
import json
import math
import ntpath
import os
from pathlib import Path, PureWindowsPath
import re
import stat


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


def _positive(value):
    """value is a real, positive, finite number (not a bool, NaN, infinity or an integer too large for a float)."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return False
    try:
        return math.isfinite(float(value)) and value > 0
    except OverflowError:
        return False
