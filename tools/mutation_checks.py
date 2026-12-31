"""Safe isolated-tree IO, syntax validation, and test-result classification for mutation spot-checks."""

import ast
import hashlib
import os
from pathlib import Path
import re
from runpy import run_path
import shutil
import stat
import subprocess
import tempfile

_siblings = run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _siblings(globals(), "rust_live_cutover_smoke", "file_size"):
    from . import rust_live_cutover_smoke as runner
    from .file_size.constants import require

EXIT_PASS = 0
EXIT_FAIL = 1
EXIT_INVALID = 2
EXIT_BLOCKED = 3
EXIT_NO_CHANGE = 4

SKIP_COPY_DIRS = frozenset({".git", "node_modules", "target", "__pycache__", ".venv", "venv"})
MAX_OUTPUT_PREVIEW = 800
_REPARSE = getattr(stat, "FILE_ATTRIBUTE_REPARSE_POINT", 0x400)
_JS_SYNTAX_SUFFIXES = frozenset({".js", ".cjs", ".mjs"})
_SYNTAX_ERR_RE = re.compile(r"(?:^|\n)\s*(?:SyntaxError|IndentationError|TabError):|error: could not compile")


def valid_python(source):
    try:
        ast.parse(source)
        return True
    except SyntaxError:
        return False


def valid_js(source, suffix):
    node = shutil.which("node")
    if not node:
        return False
    with tempfile.NamedTemporaryFile("w", encoding="utf-8", suffix=suffix, delete=False) as fh:
        fh.write(source)
        tmp_path = Path(fh.name)
    try:
        env = runner.child_env(str(tmp_path.parent))
        code, _ = runner._run([node, "--check", str(tmp_path)], b"", env, str(tmp_path.parent),
                              timeout_s=10, stderr=subprocess.DEVNULL)
        return code == 0
    except (OSError, subprocess.SubprocessError):
        return False
    finally:
        tmp_path.unlink(missing_ok=True)


def valid_candidate(source, suffix):
    ext = suffix.lower()
    if ext == ".py":
        return valid_python(source)
    if ext in _JS_SYNTAX_SUFFIXES:
        return valid_js(source, ext)
    return False


def is_link_info(info):
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & _REPARSE)


def is_link(path):
    if os.path.islink(path):
        return True
    try:
        return is_link_info(os.lstat(path))
    except OSError:
        return True


def verify_ancestors_no_link(path):
    """Verify every ancestor component from filesystem root down to path is a real non-link directory."""
    target = Path(path)
    base = Path(target.anchor) if target.is_absolute() else Path(os.getcwd())
    for ancestor in [*reversed(base.parents), base]:
        require(not os.path.islink(ancestor), f"symlink rejected: {ancestor}")
        info = os.lstat(ancestor)
        require(not is_link_info(info) and stat.S_ISDIR(info.st_mode),
                f"symlink or reparse point rejected: {ancestor}")
    parts = target.parts[1:] if target.is_absolute() else target.parts
    cur = base
    for part in parts:
        if part in ("", "."):
            continue
        if part == "..":
            cur = cur.parent
            continue
        cur = cur / part
        require(not os.path.islink(cur), f"symlink rejected: {cur}")
        info = os.lstat(cur)
        require(not is_link_info(info), f"symlink or reparse point rejected: {cur}")
    return cur


def verify_no_link_chain(root_dir, rel_target, *, expect_file=True):
    """Verify every path component from filesystem root through root_dir to rel_target has no links."""
    abs_root = Path(root_dir).absolute()
    for ancestor in [*reversed(abs_root.parents), abs_root]:
        require(not os.path.islink(ancestor), f"symlink rejected: {ancestor}")
        info = os.lstat(ancestor)
        require(not is_link_info(info) and stat.S_ISDIR(info.st_mode),
                f"root_dir ancestor must be a real directory: {ancestor}")
    cur = abs_root
    parts = rel_target.parts
    require(bool(parts), "target_file cannot equal root_dir")
    for idx, part in enumerate(parts):
        require(part not in ("", ".", ".."), "unsafe relative path component")
        cur = cur / part
        require(not os.path.islink(cur), f"symlink rejected: {cur}")
        info = os.lstat(cur)
        require(not is_link_info(info), f"symlink or reparse point rejected: {cur}")
        if idx < len(parts) - 1:
            require(stat.S_ISDIR(info.st_mode), f"expected directory component: {cur}")
        elif expect_file:
            require(stat.S_ISREG(info.st_mode), f"expected regular file: {cur}")
    return cur, info


def validate_target_path(target_file, root_dir=None):
    """Validate target_file and root_dir (including all ancestors) for links BEFORE resolving paths."""
    raw_target = Path(target_file)
    raw_root = Path(root_dir) if root_dir is not None else raw_target.parent
    verify_ancestors_no_link(raw_root)
    verify_ancestors_no_link(raw_target)
    abs_root, abs_target = Path(os.path.abspath(raw_root)), Path(os.path.abspath(raw_target))
    require(abs_target.is_relative_to(abs_root), "target_file must reside within root_dir")
    rel_target = abs_target.relative_to(abs_root)
    target, _ = verify_no_link_chain(abs_root, rel_target, expect_file=True)
    require(target.resolve().is_relative_to(abs_root.resolve()), "target_file escaped root_dir")
    return abs_root, target, rel_target


def write_mutated_safe(work_dir, rel_target, text):
    """Open without O_TRUNC, verify descriptor identity and full chain, then truncate and write."""
    dest, before = verify_no_link_chain(work_dir, rel_target, expect_file=True)
    require(dest.resolve().is_relative_to(Path(work_dir).resolve()), "mutated target escaped work_dir")
    flags = os.O_RDWR | getattr(os, "O_BINARY", 0) | getattr(os, "O_NOFOLLOW", 0)
    fd = os.open(dest, flags)
    try:
        opened = os.fstat(fd)
        require(stat.S_ISREG(opened.st_mode) and not is_link_info(opened)
                and os.path.samestat(before, opened) and opened.st_nlink <= 1,
                "mutated target changed before write")
        _, rechecked = verify_no_link_chain(work_dir, rel_target, expect_file=True)
        require(os.path.samestat(opened, rechecked), "mutated target changed before write")
        os.ftruncate(fd, 0)
        os.lseek(fd, 0, os.SEEK_SET)
        with os.fdopen(fd, "r+b") as fh:
            fd = None
            fh.write(text.encode("utf-8"))
            fh.flush()
    finally:
        if fd is not None:
            os.close(fd)


def copy_isolated_tree(src_root, dst_root):
    """Copy src_root into dst_root, refusing symlinks/junctions and skipping build caches."""
    src_root = Path(os.path.abspath(src_root))
    require(not is_link(src_root), "src_root must not be a link")
    dst_root = Path(os.path.abspath(dst_root))
    for folder, dirs, files in os.walk(src_root, followlinks=False):
        folder_path = Path(folder)
        rel = folder_path.relative_to(src_root)
        target_dir = dst_root / rel
        target_dir.mkdir(parents=True, exist_ok=True)
        dirs[:] = [d for d in dirs if d not in SKIP_COPY_DIRS and not is_link(folder_path / d)]
        for name in files:
            src_file = folder_path / name
            if is_link(src_file):
                continue
            info = os.lstat(src_file)
            if not stat.S_ISREG(info.st_mode):
                continue
            shutil.copy2(src_file, target_dir / name)


def tree_digest(root):
    root = Path(os.path.abspath(root))
    require(not is_link(root), "tree root must not be a link")
    h = hashlib.sha256()
    for folder, dirs, files in os.walk(root, followlinks=False):
        folder_path = Path(folder)
        dirs[:] = sorted(d for d in dirs if d not in SKIP_COPY_DIRS and not is_link(folder_path / d))
        for name in sorted(files):
            p = folder_path / name
            if is_link(p):
                continue
            rel = p.relative_to(root).as_posix().encode("utf-8")
            h.update(rel + b"\0" + p.read_bytes() + b"\0")
    return h.hexdigest()


_NODE_CRASH = re.compile(
    r"""(?m)^[ \t]*(?:(?:name|error):[ \t]*['"]?)?(?:SyntaxError|ReferenceError|TypeError|RangeError)\b"""
    r"""|^[ \t]*code:[ \t]*['"]?(?:MODULE_NOT_FOUND|ERR_(?!ASSERTION\b|TEST_FAILURE\b)\w+)\b"""
    r"""|^[ \t]*(?:error:[ \t]*['"]?)?(?:Error: )?Cannot find (?:module|package)\b"""
    r"""|node:internal/modules/(?:cjs|esm)/"""
)


_TAP_CRASH_NAMES = frozenset({"SyntaxError", "ReferenceError", "TypeError", "RangeError"})
_TAP_CRASH_ERR = re.compile(
    r"^(?:Error: )?(?:SyntaxError|ReferenceError|TypeError|RangeError)\b"
    r"|^(?:Error: )?Cannot find (?:module|package)\b"
)
_TAP_CRASH_MOD = re.compile(r"node:internal/modules/(?:cjs|esm)/")


def _iter_tap_diagnostics(clean):
    lines = clean.splitlines()
    i, n = 0, len(lines)
    while i < n:
        m = re.match(r"^([ \t]*)not ok \d+\b", lines[i])
        if not m:
            i += 1
            continue
        rec_indent = len(m.group(1))
        i += 1
        if i >= n:
            break
        m_start = re.match(r"^([ \t]*)---[ \t]*$", lines[i])
        if not m_start or len(m_start.group(1)) <= rec_indent:
            continue
        yaml_indent = len(m_start.group(1))
        i += 1
        fields, key, buf = {}, None, []
        while i < n:
            line = lines[i]
            m_end = re.match(r"^([ \t]*)\.\.\.[ \t]*$", line)
            if m_end and len(m_end.group(1)) == yaml_indent:
                i += 1
                break
            if line.strip() and len(line) - len(line.lstrip(" \t")) == yaml_indent:
                m_kv = re.match(r"^[ \t]*([A-Za-z_][\w-]*):[ \t]*(.*)$", line)
                if m_kv:
                    if key is not None:
                        fields.setdefault(key, "\n".join(buf))
                    key, rest = m_kv.group(1), m_kv.group(2).strip()
                    buf = [] if rest in ("", "|", "|-", "|+", ">", ">-", ">+") else [rest]
                    i += 1
                    continue
            if key is not None:
                buf.append(line)
            i += 1
        if key is not None:
            fields.setdefault(key, "\n".join(buf))
        yield fields


def _tap_fields_crash(fields):
    if "exitCode" in fields or "signal" in fields:
        return True
    name = fields.get("name", "").strip("'\"")
    code = fields.get("code", "").strip("'\"")
    if name in _TAP_CRASH_NAMES or code == "MODULE_NOT_FOUND":
        return True
    if code.startswith("ERR_") and code not in ("ERR_ASSERTION", "ERR_TEST_FAILURE"):
        return True
    if _TAP_CRASH_MOD.search(fields.get("stack", "")):
        return True
    op = fields.get("operator", "").strip().strip("'\"")
    if code == "ERR_ASSERTION" or name == "AssertionError" or bool(op):
        return False
    err_first = next((ln.strip().strip("'\"") for ln in fields.get("error", "").splitlines() if ln.strip()), "")
    return bool(_TAP_CRASH_ERR.match(err_first))


def _node_test_failure(clean):
    # Node counts a worker crashing before any test as a failed file. Require
    # evidence from a test body, not just the synthetic file-level TAP record.
    found = False
    for fields in _iter_tap_diagnostics(clean):
        # A stack is also present for import and runtime failures. Check every
        # diagnostic so a preceding assertion cannot mask a later load crash.
        if _tap_fields_crash(fields):
            return False
        ft = fields.get("failureType", "").strip("'\"")
        code = fields.get("code", "").strip("'\"")
        name = fields.get("name", "").strip("'\"")
        op = fields.get("operator", "").strip().strip("'\"")
        stack = fields.get("stack", "")
        if (ft == "testCodeFailure"
                and (code == "ERR_ASSERTION" or name == "AssertionError" or bool(op)
                     or bool(re.search(r"\b(?:AssertionError\b|TestContext\.)", stack)))):
            found = True
    if found:
        return True
    # Node's spec reporter prints file crashes as a bare 'test failed'.
    _, marker, failures = clean.partition("✖ failing tests:")
    return bool(marker and not _NODE_CRASH.search(failures)
                and re.search(r"(?m)^[ \t]*(?:AssertionError\b|at TestContext\.)", failures))


def parse_test_output(text):
    clean = re.sub(r"\x1b\[[0-9;]*m", "", text).replace("\r\n", "\n").replace("\r", "\n")
    unit_matches = list(re.finditer(
        r"(?m)^Ran (\d+) tests? in [0-9.]+s\s*\n+\s*(OK|FAILED)(?: \(([^)\n]+)\))?\s*$", clean,
    ))
    if unit_matches:
        m_unit = unit_matches[-1]
        ran, status, detail = int(m_unit[1]), m_unit[2], m_unit[3] or ""
        failed = sum(map(int, re.findall(r"(?<!expected )\bfailures=(\d+)", detail)))
        errored = sum(map(int, re.findall(r"\b(?:errors|unexpected successes)=(\d+)", detail)))
        xfail = sum(map(int, re.findall(r"\bexpected failures=(\d+)", detail)))
        skipped = sum(map(int, re.findall(r"\bskipped=(\d+)", detail))) + xfail
        passed = ran - failed - errored - skipped
        if passed < 0 or (status == "OK" and (failed > 0 or errored > 0)) or (
                status == "FAILED" and failed == 0 and errored == 0):
            return None
        return dict(collected=ran, passed=passed, failed=failed, errored=errored, skipped=skipped)
    node_counts = dict(re.findall(r"(?m)^(?:\u2139|#) (tests|pass|fail|cancelled|skipped|todo) (\d+)$", clean))
    if "tests" in node_counts:
        if "pass" not in node_counts or "fail" not in node_counts:
            return None
        ran, passed, failed = int(node_counts["tests"]), int(node_counts["pass"]), int(node_counts["fail"])
        errored = int(node_counts.get("cancelled", 0))
        skipped = int(node_counts.get("skipped", 0)) + int(node_counts.get("todo", 0))
        if passed + failed + errored + skipped != ran:
            return None
        if failed and not _node_test_failure(clean):
            errored += failed
            failed = 0
        return dict(collected=ran, passed=passed, failed=failed, errored=errored, skipped=skipped)
    cargo = re.findall(r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;", clean)
    if cargo:
        passed = sum(int(p) for p, _, _ in cargo)
        failed = sum(int(f) for _, f, _ in cargo)
        skipped = sum(int(i) for _, _, i in cargo)
        return dict(collected=passed + failed + skipped, passed=passed, failed=failed, errored=0, skipped=skipped)
    return None


def _isolated_env(tmp):
    env = runner.child_env(tmp)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return env


def run_isolated(command, cwd, tmp_home, *, timeout_s=runner.CHILD_TIMEOUT_S):
    env = _isolated_env(str(tmp_home))
    try:
        code, stdout_bytes = runner._run(command, b"", env, str(cwd), timeout_s=timeout_s, stderr=subprocess.STDOUT)
    except subprocess.TimeoutExpired:
        return {"blocked": True, "reason": f"timeout_after_{timeout_s}s", "exit_code": None, "stdout_sha256": None}
    except OSError as exc:
        return {"blocked": True, "reason": f"launch_error:{type(exc).__name__}", "exit_code": None, "stdout_sha256": None}
    output = stdout_bytes.decode("utf-8", "replace")
    return {
        "blocked": False, "exit_code": code,
        "stdout_sha256": hashlib.sha256(stdout_bytes).hexdigest(),
        "stdout_preview": output[:MAX_OUTPUT_PREVIEW],
        "parsed_counts": parse_test_output(output),
        "syntax_error": bool(_SYNTAX_ERR_RE.search(output)),
    }


def counts_contradiction(counts, code, label):
    if counts is None:
        return None
    if not isinstance(counts, dict):
        return f"invalid_{label}_counts"
    keys = ("collected", "passed", "failed", "errored", "skipped")
    if not all(k in counts and type(counts[k]) is int and counts[k] >= 0 for k in keys):
        return f"invalid_{label}_counts"
    total = counts["passed"] + counts["failed"] + counts["errored"] + counts["skipped"]
    if counts["collected"] != total:
        return f"contradictory_{label}_counts"
    if code == 0 and (counts["failed"] > 0 or counts["errored"] > 0):
        return f"contradictory_{label}_receipt"
    if code != 0 and counts["collected"] > 0 and counts["failed"] == 0 and counts["errored"] == 0:
        return f"contradictory_{label}_receipt"
    return None


def classify_nonzero(code, counts, phase, syntax_error=False, *, explicit_failed=None):
    """Return (ok, status, exit_code, reason) for a non-zero test invocation."""
    if type(code) is not int:
        return False, "INVALID", EXIT_INVALID, f"{phase}_invalid_exit_code"
    bad = counts_contradiction(counts, code, phase)
    if bad:
        return False, "INVALID", EXIT_INVALID, bad
    if syntax_error:
        return False, "INVALID", EXIT_INVALID, f"{phase}_syntax_or_parse_error"
    if code == EXIT_BLOCKED:
        return False, "BLOCKED", EXIT_BLOCKED, f"{phase}_exit_blocked"
    if code == EXIT_NO_CHANGE:
        return False, "NO_CHANGE", EXIT_NO_CHANGE, f"{phase}_exit_no_change"
    if code != 1:
        return False, "INVALID", EXIT_INVALID, f"{phase}_non_test_failure_exit_{code}"
    if counts is None and explicit_failed is None:
        return False, "INVALID", EXIT_INVALID, f"{phase}_missing_test_counts"
    if counts is not None and counts["collected"] == 0:
        return False, "INVALID", EXIT_INVALID, f"{phase}_collected_zero"
    failed = counts["failed"] if counts is not None else explicit_failed
    if type(failed) is int and failed > 0:
        return True, "FAILED_GENUINELY", EXIT_PASS, None
    return False, "INVALID", EXIT_INVALID, f"{phase}_errored_without_test_failure"


COUNT_KEYS = ("collected", "passed", "failed", "errored", "skipped")
TOP_COUNT_ALIASES = {
    "collected": "collected", "ran": "collected", "passed": "passed",
    "failed": "failed", "errored": "errored", "errors": "errored", "skipped": "skipped",
}


def norm_status(receipt):
    if "status" not in receipt:
        return "", False
    raw = receipt["status"]
    if not isinstance(raw, str) or not raw.strip():
        return "", True
    return raw.strip().upper(), False


def validate_counts_obj(counts):
    if not isinstance(counts, dict):
        return None, "counts_not_object"
    for k in COUNT_KEYS:
        if k not in counts or type(counts[k]) is not int or counts[k] < 0:
            return None, f"invalid_count_{k}"
    for k, v in counts.items():
        if type(v) is bool or (isinstance(v, int) and v < 0):
            return None, f"invalid_count_{k}"
    return {k: counts[k] for k in COUNT_KEYS}, None


def resolve_receipt_counts(receipt, label):
    """Validate counts, parsed_counts, and top-level count fields; reject bools, negatives, and conflicts."""
    counts_obj = parsed_obj = None
    if "counts" in receipt and receipt["counts"] is not None:
        counts_obj, err = validate_counts_obj(receipt["counts"])
        if err:
            return None, {}, f"invalid_{label}_{err}"
    if "parsed_counts" in receipt and receipt["parsed_counts"] is not None:
        parsed_obj, err = validate_counts_obj(receipt["parsed_counts"])
        if err:
            return None, {}, f"invalid_{label}_parsed_{err}"
    if counts_obj is not None and parsed_obj is not None and counts_obj != parsed_obj:
        return None, {}, f"conflicting_{label}_counts"
    resolved = counts_obj if counts_obj is not None else parsed_obj

    top = {}
    for raw_key, canon in TOP_COUNT_ALIASES.items():
        if raw_key in receipt and receipt[raw_key] is not None:
            val = receipt[raw_key]
            if type(val) is not int or val < 0:
                return None, {}, f"invalid_{label}_count_{raw_key}"
            if canon in top and top[canon] != val:
                return None, {}, f"conflicting_{label}_counts"
            top[canon] = val
    if resolved is not None:
        for canon, val in top.items():
            if resolved[canon] != val:
                return None, {}, f"conflicting_{label}_counts"
    elif top:
        if "collected" in top and sum(top.get(k, 0) for k in COUNT_KEYS[1:]) > top["collected"]:
            return None, {}, f"contradictory_{label}_counts"
        if all(k in top for k in COUNT_KEYS):
            resolved = {k: top[k] for k in COUNT_KEYS}
    return resolved, top, None
