"""Run the Rust-native CORE gate and publish an atomic gate_queue receipt."""
import argparse
import json
import os
from pathlib import Path
from runpy import run_path
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
sys.dont_write_bytecode = True
_sibling_imports = run_path(str(ROOT / "tools" / "checkout_imports.py"))["sibling_imports"]
with _sibling_imports(globals(), "verify_suites"):
    from . import verify_suites as suites

PYTHON = [sys.executable, "-I", "-B", "-X", "utf8"]


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT)


def bytecode_snapshot(root):
    """Record cache directories and bytecode files, never traversing links/junctions."""
    caches, files = set(), {}

    def fail(error):
        raise error

    def linked(path):
        # is_junction is available on Python 3.12+; the lstat fallback also
        # protects older supported Windows Pythons from reparse-point walks.
        return (path.is_symlink() or getattr(path, "is_junction", lambda: False)()
                or bool(getattr(path.lstat(), "st_file_attributes", 0) & 0x400))

    for folder, directories, names in os.walk(root, followlinks=False, onerror=fail):
        directories[:] = [name for name in directories
                          if name not in {".git", "target", "node_modules"} and not linked(Path(folder) / name)]
        if "__pycache__" in directories:
            caches.add((Path(folder) / "__pycache__").relative_to(root).as_posix())
        for name in names:
            path = Path(folder) / name
            if name.endswith(".pyc") and not linked(path):
                info = path.stat()
                files[path.relative_to(root).as_posix()] = (info.st_mtime_ns, info.st_size)
    return caches, files


def web_node_tests(root=ROOT):
    """Every node:test regular file under tests/ (web dashboard and Android), in a stable order."""
    tests_dir = root / "tests"
    if not tests_dir.is_dir():
        return []
    return sorted(path.relative_to(root).as_posix() for path in tests_dir.rglob("*.test.*")
                  if path.is_file() and "node_modules" not in path.parts)


def run_web_node(root=ROOT, *, emit=suites.safe_print, deadline=None, abort=None):
    """Run all discovered node:test files under root/tests/, failing closed if none exist."""
    files = web_node_tests(root)
    node = shutil.which("node") or "node"
    argv = [node, "--test", "--test-reporter=spec", *files]
    if not files:
        emit("web_node: no tests/**/*.test.* files discovered\n")
        return dict(name="web_node", argv=argv, returncode=1, seconds=0.0,
                    ran=0, skipped=0, failed=1, executed=False)
    return run("web_node", argv, cwd=root, emit=emit, deadline=deadline, abort=abort)


def run(name, argv, cwd=ROOT, *, emit=suites.safe_print, deadline=None, abort=None):
    start = time.monotonic()
    if deadline is not None and start >= deadline:
        emit(f"{name}: CORE timeout before launch\n")
        return dict(name=name, argv=argv, returncode=124, seconds=0.0,
                    ran=0, skipped=0, failed=1, executed=False)
    executed = False
    ran = failed = skipped = 0
    try:
        abort = abort or suites.Abort()
        if abort.event.is_set():
            return dict(name=name, argv=argv, returncode=1, seconds=0.0,
                        ran=0, skipped=0, failed=1, executed=False)
        with (subprocess.Popen(argv, cwd=cwd, stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                               text=True, encoding="utf-8", errors="replace",
                               start_new_session=os.name != "nt") as proc,
              suites.watchdog(proc, deadline, abort) as wait):
            for line in proc.stdout:
                emit(line)
                cargo = re.match(r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;", line)
                if cargo:
                    passed, failures, ignored = map(int, cargo.groups())
                    ran += passed + failures + ignored
                    failed += failures
                    skipped += ignored
                if name == "desktop_frontend":
                    summary = re.sub(r"\x1b\[[0-9;]*m", "", line).strip()
                    if summary.startswith("Tests "):
                        counts = {label: int(n) for n, label in
                                  re.findall(r"(\d+) (passed|failed|skipped|todo)\b", summary)}
                        ran = sum(counts.values())
                        failed = counts.get("failed", 0)
                        skipped = counts.get("skipped", 0) + counts.get("todo", 0)
                if name == "web_node":
                    # node --test summary, from the spec ("\u2139 tests 534") or TAP ("# tests 534") reporter.
                    summary = re.sub(r"\x1b\[[0-9;]*m", "", line).strip()
                    node = re.match(r"(?:\u2139|#) (tests|fail|skipped|todo) (\d+)$", summary)
                    if node:
                        label, n = node[1], int(node[2])
                        if label == "tests":
                            ran = n
                        elif label == "fail":
                            failed = n
                        else:
                            skipped += n
                tests = re.match(r"Ran (\d+) tests? in ", line)
                if tests:
                    ran = int(tests[1])
                if line.startswith(("OK", "FAILED")):
                    skipped += sum(map(int, re.findall(r"skipped=(\d+)", line)))
                    failed += sum(map(int, re.findall(r"(?:failures|errors|unexpected successes)=(\d+)", line)))
            code, expired = wait()
        executed = not expired and (deadline is None or time.monotonic() < deadline)
        if not executed:
            emit(f"{name}: CORE timeout\n")
            code = 124
    except OSError as error:
        emit(f"{name}: {error}\n")
        code = 1
    if failed or (name not in {"docs", "desktop_npm_ci"} and ran <= skipped):
        code = code or 1
    result = dict(name=name, argv=argv, returncode=code, seconds=round(time.monotonic()-start, 3),
                  ran=ran, skipped=skipped, failed=failed or int(bool(code)))
    if not executed:
        result["executed"] = False
    return result


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", action="append", help="comma-separated or repeatable: "
                        + ", ".join(suites.SUITES) + " (default: core)")
    parser.add_argument("--json", type=Path)
    parser.add_argument("--serial", action="store_true", help="stream each command sequentially")
    parser.add_argument("--max-workers", type=suites.positive_int, default=2,
                        help="maximum concurrent checks (default: 2)")
    parser.add_argument("--core-timeout", type=suites.positive_int,
                        help="shared time limit in seconds, including desktop setup")
    args = parser.parse_args(argv)
    selected = suites.select_suites(parser, args.suite)
    names = [name for suite in selected for name in suites.SUITES[suite]]
    head = git("rev-parse", "HEAD").decode().strip()
    initial = git("status", "--porcelain", "-z")
    caches, files = bytecode_snapshot(ROOT)
    start = time.monotonic()
    deadline = start + args.core_timeout if args.core_timeout else None
    desktop = ROOT / "desktop"
    npm = shutil.which("npm.cmd" if os.name == "nt" else "npm") or "npm"
    commands = {
        "rust": ["cargo", "test", "--manifest-path", "rust/Cargo.toml", "--workspace", "--locked"],
        "desktop_rust": ["cargo", "test", "--manifest-path", "desktop/src-tauri/Cargo.toml"],
        "desktop_frontend": [npm, "test"],
        "docs": [*PYTHON, "tools/check_docs_links.py"],
        "python": [*PYTHON, "-m", "unittest", "discover", "-s", "tests", "-p", "test_*.py", "-v"],
    }

    def launch(name, emit, abort):
        if name == "web_node":
            return run_web_node(ROOT, emit=emit, deadline=deadline, abort=abort)
        cwd = desktop if name == "desktop_frontend" else ROOT
        return run(name, commands[name], cwd, emit=emit, deadline=deadline, abort=abort)

    preflight = None
    # Web tests import jsdom via desktop/package.json. Python's generated-client
    # test uses the same installation for tsc and otherwise may silently skip.
    dependencies = desktop / "node_modules"
    if (("desktop_frontend" in names and not (dependencies / ".bin" / "vitest").exists())
            or ("web_node" in names and not (dependencies / "jsdom" / "package.json").is_file())
            or ("python" in names and not (dependencies / "typescript" / "bin" / "tsc").is_file())):
        preflight = run("desktop_npm_ci", [npm, "ci", "--no-audit", "--no-fund"], desktop,
                        deadline=deadline)
    if preflight and preflight["returncode"]:
        print("desktop npm ci failed", file=sys.stderr)
        checks = []
    else:
        checks = suites.execute(names, launch, 1 if args.serial else args.max_workers)
    seconds = round(time.monotonic() - start, 3)
    final_caches, final_files = bytecode_snapshot(ROOT)
    added = sorted(final_caches - caches)
    changed = sorted(k for k, v in final_files.items() if files.get(k) != v)
    drift = head != git("rev-parse", "HEAD").decode().strip() or initial != git("status", "--porcelain", "-z")
    report = suites.receipt(selected, checks, head=head, initial=initial, drift=drift, added=added,
                            changed=changed, preflight=preflight, seconds=seconds)
    destination = args.json
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", suffix=".json",
                                     dir=destination.parent if destination else None, delete=False) as f:
        json.dump(report, f, indent=2)
        f.write("\n")
    if destination:
        os.replace(f.name, destination)
    label = "CORE" if report["core_lane"] == "full_core" else "Focused"
    print(f"{label} {report['status']} at {head}. {suites.totals(checks)}. Receipt: {destination or f.name}")
    return int(report["status"] != "passed")


if __name__ == "__main__":
    raise SystemExit(main())
