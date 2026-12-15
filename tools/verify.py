"""Run the Rust-native CORE gate and publish an atomic gate_queue receipt."""
import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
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


def run_web_node(root=ROOT):
    """Run all discovered node:test files under root/tests/, failing closed if none exist."""
    files = web_node_tests(root)
    node = shutil.which("node") or "node"
    argv = [node, "--test", "--test-reporter=spec", *files]
    if not files:
        print("web_node: no tests/**/*.test.* files discovered", file=sys.stderr)
        return dict(name="web_node", argv=argv, returncode=1, seconds=0.0, ran=0, skipped=0, failed=1)
    return run("web_node", argv, cwd=root)


def _safe_print(line):
    try:
        print(line, end="", flush=True)
    except UnicodeEncodeError:
        enc = sys.stdout.encoding or "ascii"
        print(line.encode(enc, "replace").decode(enc), end="", flush=True)


def run(name, argv, cwd=ROOT):
    start = time.monotonic()
    ran = failed = skipped = 0
    try:
        with subprocess.Popen(argv, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              text=True, encoding="utf-8", errors="replace") as proc:
            for line in proc.stdout:
                _safe_print(line)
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
            code = proc.wait()
    except OSError as error:
        print(error, file=sys.stderr)
        code = 1
    if name != "docs" and ran <= skipped:
        code = code or 1
    return dict(name=name, argv=argv, returncode=code, seconds=round(time.monotonic()-start, 3),
                ran=ran, skipped=skipped, failed=failed or int(bool(code)))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--suite", choices=["core"], default="core")
    parser.add_argument("--json", type=Path)
    parser.add_argument("--serial", action="store_true", help="run CORE sequentially (default)")
    parser.add_argument("--core-timeout", type=int, default=None, help="optional timeout forwarded by gate_queue")
    args = parser.parse_args()
    head = git("rev-parse", "HEAD").decode().strip()
    initial = git("status", "--porcelain", "-z")
    caches, files = bytecode_snapshot(ROOT)
    npm = shutil.which("npm.cmd" if os.name == "nt" else "npm") or "npm"
    desktop_dir = ROOT / "desktop"
    if not (desktop_dir / "node_modules" / ".bin").exists():
        install = run("desktop_npm_ci", [npm, "ci", "--no-audit", "--no-fund"], desktop_dir)
        if install["returncode"]:
            print("desktop npm ci failed", file=sys.stderr)
    checks = [
        run("rust", ["cargo", "test", "--manifest-path", "rust/Cargo.toml", "--workspace", "--locked"]),
        run("desktop_rust", ["cargo", "test", "--manifest-path", "desktop/src-tauri/Cargo.toml"]),
        run("desktop_frontend", [npm, "test"], desktop_dir),
        run("docs", [*PYTHON, "tools/check_docs_links.py"]),
        run("python", [*PYTHON, "-m", "unittest", "discover", "-s", "tests", "-p", "test_*.py", "-v"]),
        run_web_node(),
    ]
    final_caches, final_files = bytecode_snapshot(ROOT)
    added = sorted(final_caches - caches)
    changed = sorted(k for k, v in final_files.items() if files.get(k) != v)
    drift = head != git("rev-parse", "HEAD").decode().strip() or initial != git("status", "--porcelain", "-z")
    failed = any(c["returncode"] for c in checks) or bool(added or changed or drift)
    status = "failed" if failed else "passed"
    counts = {key: sum(c[key] for c in checks) for key in ("ran", "failed", "skipped")}
    attempt = dict(**counts, status=status, returncode=int(failed), seconds=sum(c["seconds"] for c in checks))
    # This module name is the full CORE identifier in the external gate receipt schema.
    module = dict(**attempt, suite="core", name="unittest discovery", attempts=[attempt])
    report = dict(head=head, dirty=bool(initial or drift), status=status, core_lane="full_core",
                  changed_path_count=None, changed_base=None, selected_suites=["core"],
                  suites={"core": counts}, modules=[module], checks=checks, retried=[],
                  new_bytecode_caches=added, new_bytecode_files=changed, bytecode_scan_error=None)
    destination = args.json
    with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", suffix=".json",
                                     dir=destination.parent if destination else None, delete=False) as f:
        json.dump(report, f, indent=2)
        f.write("\n")
    if destination:
        os.replace(f.name, destination)
    print(f"CORE {status} at {head}. {counts}. Receipt: {destination or f.name}")
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
