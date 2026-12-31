"""Opt-in locked mobile verification suite (npm ci, tsc, node:test, Android Metro export)."""
import hashlib
import os
from pathlib import Path
import re
from runpy import run_path
import shutil
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
MANIFEST_FILES = ("package.json", "package-lock.json")
BUNDLE_SUFFIXES = (".hbc", ".js", ".bundle")
_ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
_NODE_SUMMARY_RE = re.compile(r"(?:\u2139|#) (tests|fail|skipped|todo) (\d+)$")

_siblings = run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _siblings(globals(), "verify_suites"):
    from . import verify_suites as suites


def mobile_node_tests(root=ROOT):
    """Discover all node:test files under root/mobile/tests/ in deterministic order."""
    tests_dir = Path(root) / "mobile" / "tests"
    if not tests_dir.is_dir():
        return []
    return sorted(
        path.relative_to(Path(root) / "mobile").as_posix()
        for path in tests_dir.rglob("*.test.*")
        if path.is_file() and "node_modules" not in path.parts
    )


def snapshot_manifests(mobile_dir):
    """Return SHA-256 digests for mobile/package.json and mobile/package-lock.json (None if absent)."""
    out = {}
    for name in MANIFEST_FILES:
        path = Path(mobile_dir) / name
        out[name] = hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None
    return out


def parse_node_test_counts(output):
    """Extract (ran, failed, skipped) from node:test spec or TAP output."""
    ran = failed = skipped = 0
    for raw_line in output.splitlines():
        line = _ANSI_RE.sub("", raw_line).strip()
        match = _NODE_SUMMARY_RE.match(line)
        if not match:
            continue
        label, count = match[1], int(match[2])
        if label == "tests":
            ran = count
        elif label == "fail":
            failed = count
        else:
            skipped += count
    return ran, failed, skipped


def has_android_bundle(export_dir):
    """Return True when a non-empty Android JS/Hermes bundle exists under export_dir."""
    out = Path(export_dir)
    if not out.is_dir():
        return False
    for path in out.rglob("*"):
        if not path.is_file() or path.stat().st_size <= 0:
            continue
        rel = path.relative_to(out).as_posix().lower()
        if path.suffix.lower() in BUNDLE_SUFFIXES and ("android" in rel or "_expo/static/js" in rel):
            return True
    return False


def _fail_result(argv, start, *, step, message, steps, ran=0, skipped=0, failed=1):
    return dict(
        name="mobile", argv=list(argv), returncode=1,
        seconds=round(time.monotonic() - start, 3),
        ran=ran, skipped=skipped, failed=failed,
        failed_step=step, error=message, steps=steps,
    )


def run_mobile_suite(root=ROOT, *, emit=suites.safe_print, deadline=None, abort=None,
                     step_runner=None):
    """Run locked mobile npm ci, tsc, node:test, and Android Metro export checks."""
    if step_runner is None:
        raise ValueError("step_runner is required (run via tools/verify.py --suite mobile)")
    start = time.monotonic()
    mobile_dir = Path(root) / "mobile"
    npm = shutil.which("npm.cmd" if os.name == "nt" else "npm") or "npm"
    npx = shutil.which("npx.cmd" if os.name == "nt" else "npx") or "npx"
    steps = []

    before = snapshot_manifests(mobile_dir)
    for name in MANIFEST_FILES:
        if before[name] is None:
            msg = f"missing mobile/{name}"
            emit(f"mobile: {msg}\n")
            return _fail_result([npm, "ci"], start, step="manifests", message=msg, steps=steps)

    entry = mobile_dir / "index.ts"
    if not entry.is_file():
        msg = "missing mobile/index.ts"
        emit(f"mobile: {msg}\n")
        return _fail_result([npx, "expo", "export"], start, step="entry", message=msg, steps=steps)

    tests = mobile_node_tests(root)
    if not tests:
        msg = "no mobile/tests/*.test.* files discovered"
        emit(f"mobile: {msg}\n")
        return _fail_result([npx, "tsx", "--test"], start, step="test_discovery", message=msg, steps=steps)

    def run_checked(step_name, argv):
        res, output = step_runner(step_name, argv, mobile_dir, emit=emit, deadline=deadline, abort=abort)
        steps.append(dict(step=step_name, returncode=res["returncode"], seconds=res["seconds"]))
        return res, output

    # 1. Clean locked install (fails on lockfile mismatch)
    ci_argv = [npm, "ci", "--no-audit", "--no-fund"]
    ci_res, _ = run_checked("npm_ci", ci_argv)
    if ci_res["returncode"] != 0:
        return _fail_result(ci_argv, start, step="npm_ci", message="mobile npm ci failed", steps=steps)

    # 2. Strict TypeScript typecheck
    tsc_argv = [npm, "run", "typecheck"]
    tsc_res, _ = run_checked("typecheck", tsc_argv)
    if tsc_res["returncode"] != 0:
        return _fail_result(tsc_argv, start, step="typecheck", message="mobile typecheck failed", steps=steps)

    # 3. Discovered node:test suite (no Jest, fails on zero tests or all-skipped)
    test_argv = [npx, "--no-install", "tsx", "--test", "--test-reporter=spec", *tests]
    test_res, test_output = run_checked("test", test_argv)
    ran, failed, skipped = parse_node_test_counts(test_output)
    if test_res["returncode"] != 0 or failed > 0 or ran <= skipped:
        msg = "mobile node:test failed" if (test_res["returncode"] != 0 or failed > 0) else "mobile node:test ran no passing tests"
        return _fail_result(
            test_argv, start, step="test", message=msg, steps=steps,
            ran=ran, skipped=skipped, failed=failed or 1,
        )

    # 4. Non-dev Android Expo/Metro export to a fresh isolated directory
    with tempfile.TemporaryDirectory(prefix="orbis-mobile-export-") as export_dir:
        export_argv = [
            npx, "--no-install", "expo", "export",
            "--platform", "android", "--output-dir", export_dir, "--clear",
        ]
        exp_res, _ = run_checked("android_export", export_argv)
        if exp_res["returncode"] != 0:
            return _fail_result(
                export_argv, start, step="android_export",
                message="mobile Android Expo export failed", steps=steps, ran=ran, skipped=skipped,
            )
        if not has_android_bundle(export_dir):
            return _fail_result(
                export_argv, start, step="android_export",
                message="mobile Android Expo export produced no JS/Hermes bundle",
                steps=steps, ran=ran, skipped=skipped,
            )

    # 5. Assert no manifest or lockfile drift
    after = snapshot_manifests(mobile_dir)
    changed = [name for name in MANIFEST_FILES if before[name] != after[name]]
    if changed:
        msg = f"mobile manifest/lockfile changed during verification: {', '.join(changed)}"
        emit(f"mobile: {msg}\n")
        return _fail_result(ci_argv, start, step="manifest_diff", message=msg, steps=steps, ran=ran, skipped=skipped)

    return dict(
        name="mobile", argv=test_argv, returncode=0,
        seconds=round(time.monotonic() - start, 3),
        ran=ran, skipped=skipped, failed=0, steps=steps,
    )
