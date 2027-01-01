"""Select CORE checks, schedule independent processes and build gate receipts."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import os
import re
from pathlib import Path
from runpy import run_path
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

_siblings = run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _siblings(globals(), "mutation_checks"):
    from .mutation_checks import parse_test_output

if os.name == "nt":
    import ctypes
    from ctypes import wintypes

    _kernel = ctypes.WinDLL("kernel32")
    _kernel.CreateJobObjectW.restype = wintypes.HANDLE
    _kernel.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    _kernel.TerminateJobObject.argtypes = (wintypes.HANDLE, wintypes.UINT)
    _kernel.SetInformationJobObject.argtypes = (wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p,
                                                wintypes.DWORD)
    _kernel.CloseHandle.argtypes = (wintypes.HANDLE,)


CORE = ("rust", "desktop_rust", "desktop_frontend", "docs", "python", "web_node")
# CORE as focused suites, for a request that mixes it with others.
SPLIT_CORE = ("rust", "desktop", "docs", "python", "web")
# Python tests invoke Cargo and depend on binaries built by the Rust checks.
CARGO_GROUP = ("rust", "desktop_rust", "rust_clippy", "desktop_clippy", "python")
SUITES = {
    "core": CORE,
    "rust": ("rust",),
    "desktop": ("desktop_rust", "desktop_frontend"),
    "desktop_rust": ("desktop_rust",),
    "desktop_frontend": ("desktop_frontend",),
    "docs": ("docs",),
    "python": ("python",),
    "web": ("web_node",),
    "mobile": ("mobile",),
    # Opt-in suites outside CORE.
    "clippy": ("rust_clippy", "desktop_clippy"),
    "typecheck": ("desktop_typecheck",),
    "android": ("android",),
    "quality": ("quality_rules", "quality_sources"),
}
NON_TESTS = frozenset({
    "docs", "desktop_npm_ci", "mobile_npm_ci", "mobile_typecheck", "mobile_android_export",
    "rust_clippy", "desktop_clippy", "desktop_typecheck", "android", "quality_rules", "quality_sources",
})


def opt_in_commands(python, npm, base):
    """Commands for the clippy, typecheck, android and quality suites."""
    clippy = ["--locked", "--all-targets", "--", "-D", "warnings"]
    return {
        "rust_clippy": ["cargo", "clippy", "--manifest-path", "rust/Cargo.toml", "--workspace", *clippy],
        "desktop_clippy": ["cargo", "clippy", "--manifest-path", "desktop/src-tauri/Cargo.toml", *clippy],
        "desktop_typecheck": [npm, "--prefix", "desktop", "run", "typecheck"],
        "android": [*python, "android/fw-app/build_fw_apk.py", "--unsigned"],
        # Without --head both tools also cover uncommitted changes.
        "quality_rules": [*python, "tools/ai_lint/cli.py", "--base-sha", base, "--jsonl"],
        "quality_sources": [shutil.which("node") or "node", "tools/lint_sources.mjs", "--base-sha", base, "--jsonl"],
    }


def positive_int(value):
    number = int(value)
    if number < 1:
        raise argparse.ArgumentTypeError("expected a positive integer")
    return number


def select_suites(parser, flags):
    requested = {token.strip() for flag in flags or ["core"] for token in flag.split(",")}
    unknown = requested.difference(SUITES)
    if unknown:
        parser.error(f"invalid suite {sorted(unknown)[0]!r} (choose from {', '.join(SUITES)})")
    if requested == {"core"}:
        return ["core"]
    # A mixed request remains focused even when its union covers every check.
    if "core" in requested:
        requested = (requested - {"core"}) | set(SPLIT_CORE)
    if "desktop" in requested:
        requested.difference_update(SUITES["desktop"])
    return [name for name in SUITES if name in requested]


def impact_suites(plan, requested=()):
    """A package-filtered run can never attest full CORE, even with every check.

    Change filtering narrows CORE only. A requested suite outside CORE always runs."""
    chosen = {suite for suite in requested if set(SUITES[suite]).isdisjoint(CORE)}
    if plan["full"]:
        if not chosen:
            return ["core"]
        chosen.update(SPLIT_CORE)
    else:
        chosen.update(suite for suite, checks in SUITES.items()
                      if len(checks) == 1 and checks[0] in plan["selected_suites"])
    return [suite for suite in SUITES if suite in chosen]


def safe_print(line):
    try:
        print(line, end="", flush=True)
    except UnicodeEncodeError:
        enc = sys.stdout.encoding or "ascii"
        print(line.encode(enc, "replace").decode(enc), end="", flush=True)


def windows_job(proc):
    # A launcher may exit while its descendants still have the output pipe.
    # Keep a job handle so timeout cleanup does not need a live parent PID.
    class BasicLimits(ctypes.Structure):
        _fields_ = [
            ("PerProcessUserTimeLimit", ctypes.c_int64), ("PerJobUserTimeLimit", ctypes.c_int64),
            ("LimitFlags", wintypes.DWORD), ("MinimumWorkingSetSize", ctypes.c_size_t),
            ("MaximumWorkingSetSize", ctypes.c_size_t), ("ActiveProcessLimit", wintypes.DWORD),
            ("Affinity", ctypes.c_size_t), ("PriorityClass", wintypes.DWORD),
            ("SchedulingClass", wintypes.DWORD),
        ]

    class ExtendedLimits(ctypes.Structure):
        _fields_ = [("BasicLimitInformation", BasicLimits), ("IoInfo", ctypes.c_uint64 * 6),
                    ("ProcessMemoryLimit", ctypes.c_size_t), ("JobMemoryLimit", ctypes.c_size_t),
                    ("PeakProcessMemoryUsed", ctypes.c_size_t), ("PeakJobMemoryUsed", ctypes.c_size_t)]

    info = ExtendedLimits()
    info.BasicLimitInformation.LimitFlags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    job = _kernel.CreateJobObjectW(None, None)
    if not job:
        return None
    # JobObjectExtendedLimitInformation = 9
    if (_kernel.SetInformationJobObject(job, 9, ctypes.byref(info), ctypes.sizeof(info))
            and _kernel.AssignProcessToJobObject(job, int(proc._handle))):
        return job
    _kernel.CloseHandle(job)
    return None


def stop_tree(proc, job):
    """Terminate the whole test command, including children holding stdout open."""
    try:
        if job and _kernel.TerminateJobObject(job, 124):
            return
        if os.name == "nt":
            subprocess.run(["taskkill", "/PID", str(proc.pid), "/T", "/F"],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                           creationflags=subprocess.CREATE_NO_WINDOW, timeout=10)
        else:
            os.killpg(proc.pid, signal.SIGKILL)
            return
    except (OSError, subprocess.TimeoutExpired):
        pass
    try:
        proc.kill()
    except OSError:
        pass


class Abort:
    def __init__(self):
        self.event = threading.Event()
        self.lock = threading.Lock()
        self.active = {}

    def cancel(self):
        self.event.set()
        with self.lock:
            for proc, job in self.active.items():
                stop_tree(proc, job)


@contextmanager
def watchdog(proc, deadline, abort):
    """Serialize reaping with both timer and caller cancellation."""
    job = windows_job(proc) if os.name == "nt" else None
    expired = False

    def expire():
        nonlocal expired
        with abort.lock:
            if proc in abort.active:
                expired = True
                stop_tree(proc, job)

    def wait():
        # Only poll after pipe EOF. An exited launcher may still own a live group.
        while True:
            with abort.lock:
                code = proc.poll()
                if code is not None:
                    del abort.active[proc]
                    return code, expired
            time.sleep(0.05)

    timer = None
    try:
        with abort.lock:
            abort.active[proc] = job
            # Cancellation may have raced Popen or job assignment.
            if abort.event.is_set():
                stop_tree(proc, job)
        if deadline is not None:
            timer = threading.Timer(max(0, deadline - time.monotonic()), expire)
            timer.start()
        yield wait
    finally:
        with abort.lock:
            if proc in abort.active:
                del abort.active[proc]
                stop_tree(proc, job)
        if timer:
            timer.cancel()
            timer.join()
        if job:
            _kernel.CloseHandle(job)


def collect_node_summary(counts, line):
    """Read one spec or TAP summary line, including colored output."""
    summary = re.sub(r"\x1b\[[0-9;]*m", "", line).strip()
    match = re.fullmatch(r"(?:\u2139|#) (tests|pass|fail|skipped|todo) (\d+)", summary)
    if match:
        counts[match[1]] = int(match[2])


def node_counts(counts):
    skipped = counts.get("skipped", 0) + counts.get("todo", 0)
    failed = counts.get("fail", 0)
    ran = counts.get("tests", 0)
    if counts.get("pass") == 0 and ran > skipped and not failed:
        failed = 1
    return ran, failed, skipped


def run(name, argv, launch, *, emit=safe_print, deadline=None, abort=None):
    start = time.monotonic()
    if deadline is not None and start >= deadline:
        emit(f"{name}: CORE timeout before launch\n")
        return dict(name=name, argv=argv, returncode=124, seconds=0.0,
                    ran=0, skipped=0, failed=1, executed=False)
    executed = False
    ran = failed = skipped = 0
    node_summary = {}
    unittest_ran = None
    try:
        abort = abort or Abort()
        if abort.event.is_set():
            return dict(name=name, argv=argv, returncode=1, seconds=0.0,
                        ran=0, skipped=0, failed=1, executed=False)
        with launch() as proc, watchdog(proc, deadline, abort) as wait:
            for line in proc.stdout:
                emit(line)
                cargo = re.match(r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;", line)
                if cargo:
                    passed, failures, ignored = map(int, cargo.groups())
                    ran += passed + failures + ignored
                    failed += failures
                    skipped += ignored
                if name in ("desktop_frontend", "python"):
                    line = re.sub(r"\x1b\[[0-9;]*m", "", line)
                if name == "desktop_frontend":
                    summary = line.strip()
                    if summary.startswith("Tests "):
                        counts = {label: int(n) for n, label in
                                  re.findall(r"(\d+) (passed|failed|skipped|todo)\b", summary)}
                        ran = sum(counts.values())
                        failed = counts.get("failed", 0)
                        skipped = counts.get("skipped", 0) + counts.get("todo", 0)
                if name in ("web_node", "mobile_test"):
                    collect_node_summary(node_summary, line)
                if name == "python":
                    # Keep only the summary lines, even for verbose test discovery.
                    if line.startswith("Ran "):
                        unittest_ran = line
                    elif unittest_ran and line.startswith(("OK", "FAILED")):
                        counts = parse_test_output(unittest_ran + "\n" + line)
                        if counts is None:
                            failed += 1
                        else:
                            ran = counts["collected"]
                            skipped += counts["skipped"]
                            failed += counts["failed"] + counts["errored"]
                        unittest_ran = None
            code, expired = wait()
        executed = not expired and (deadline is None or time.monotonic() < deadline)
        if not executed:
            emit(f"{name}: CORE timeout\n")
            code = 124
    except OSError as error:
        emit(f"{name}: {error}\n")
        code = 1
    if name in ("web_node", "mobile_test"):
        ran, failed, skipped = node_counts(node_summary)
    if failed or (name not in NON_TESTS and ran <= skipped):
        code = code or 1
    result = dict(name=name, argv=argv, returncode=code, seconds=round(time.monotonic()-start, 3),
                  ran=ran, skipped=skipped, failed=failed or int(bool(code)))
    if not executed:
        result["executed"] = False
    return result


class GuardrailRunner:
    """Keep supplemental tools and their descendants on the CORE clock."""

    def __init__(self, deadline, abort, launch):
        self.launch = launch
        self.deadline = deadline
        self.abort = abort or Abort()

    def check(self):
        if self.abort.event.is_set():
            raise InterruptedError("CORE cancelled")
        if self.deadline is not None and time.monotonic() >= self.deadline:
            raise TimeoutError("CORE timeout")

    def run(self, argv, *, cwd=None, env=None, data=None, timeout_s=None):
        self.check()
        deadline = self.deadline
        if timeout_s is not None:
            child_limit = time.monotonic() + timeout_s
            deadline = min(deadline, child_limit) if deadline is not None else child_limit
        # File-backed input and stderr avoid blocking on a full pipe. Keep stdout
        # open until EOF so the watchdog also owns descendants of a short-lived CLI.
        with tempfile.TemporaryFile() as source, tempfile.TemporaryFile() as errors:
            if data:
                source.write(data)
                source.seek(0)
            with (self.launch(argv, cwd, env, source, errors) as proc,
                  watchdog(proc, deadline, self.abort) as wait):
                stdout = proc.stdout.read()
                code, expired = wait()
            self.check()
            if expired or (deadline is not None and time.monotonic() >= deadline):
                raise TimeoutError("guardrail child timeout")
            errors.seek(0)
            return subprocess.CompletedProcess(argv, code, stdout, errors.read())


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


def web_node_tests(root=Path(__file__).resolve().parents[1]):
    """Every node:test regular file under tests/ (web dashboard and Android), in a stable order."""
    tests_dir = root / "tests"
    if not tests_dir.is_dir():
        return []
    return sorted(path.relative_to(root).as_posix() for path in tests_dir.rglob("*.test.*")
                  if path.is_file() and "node_modules" not in path.parts)


def execute(names, launch, max_workers, *, abort=None):
    """Keep Cargo commands on one worker. Only the caller prints buffered logs."""
    abort = abort or Abort()
    if max_workers == 1 or len(names) == 1:
        return [launch(name, safe_print, abort) for name in names]

    cargo = [name for name in CARGO_GROUP if name in names]
    groups = [[name] for name in names if name not in CARGO_GROUP]
    if cargo:
        groups.insert(0, cargo)

    def run_group(group):
        results = {}
        for name in group:
            if abort.event.is_set():
                break
            results[name] = launch(name, logs[name].write, abort)
        return results

    with ExitStack() as stack:
        logs = {name: stack.enter_context(tempfile.TemporaryFile(mode="w+", encoding="utf-8"))
                for name in names}
        pool = ThreadPoolExecutor(max_workers=min(max_workers, len(groups)))
        try:
            pending = {}
            for group in groups:
                future = pool.submit(run_group, group)
                for name in group:
                    pending[name] = future

            # Logs and receipt checks follow selection order, independent of worker order.
            results = []
            for name in names:
                check = pending[name].result()[name]
                verdict = "FAIL" if check["returncode"] else "PASS"
                safe_print(f"\n=== [{name}] {verdict} ({check['seconds']:.3f}s) ===\n")
                logs[name].seek(0)
                for line in logs[name]:
                    safe_print(line)
                results.append(check)
            return results
        except BaseException:
            abort.cancel()
            raise
        finally:
            pool.shutdown(wait=True, cancel_futures=True)


def totals(checks):
    return {key: sum(check[key] for check in checks) for key in ("ran", "failed", "skipped")}


def module(suite, name, counts, failed, seconds):
    attempt = dict(**counts, status="failed" if failed else "passed", returncode=int(failed),
                   seconds=seconds)
    return dict(**attempt, suite=suite, name=name, attempts=[attempt])


def receipt(selected, checks, *, head, initial, drift, added, changed, preflight, seconds,
            guardrail_checks=None):
    expected = tuple(name for suite in selected for name in SUITES[suite])
    actual = tuple(check["name"] for check in checks)
    complete = actual == expected and all(check.get("executed", True) for check in checks)
    # Supplemental checks cannot substitute for any required suite command.
    if guardrail_checks is not None:
        complete = complete and any(row["ran"] for row in guardrail_checks)
        checks = [*checks, *guardrail_checks]
    failed = (not complete or not checks or bool(drift or added or changed)
              or any(c["returncode"] or c["failed"] for c in checks)
              or bool(preflight and preflight["returncode"]))
    # Scope records the request. Incomplete execution must fail that same gate.
    full = selected == ["core"]
    if full:
        suites = {"core": totals(checks)}
        modules = [module("core", "unittest discovery", suites["core"], failed, seconds)]
    else:
        suites, modules = {}, []
        for suite in selected:
            rows = [c for c in checks if c["name"] in SUITES[suite]]
            suites[suite] = totals(rows)
            for row in rows:
                modules.append(module(suite, row["name"], totals([row]),
                                      bool(row["returncode"] or row["failed"]), row["seconds"]))
        if guardrail_checks is not None:
            counts = totals(guardrail_checks)
            suites["guardrails"] = counts
            modules.append(module("guardrails", "safety guardrails", counts,
                                  not counts["ran"] or any(c["returncode"] or c["failed"] for c in guardrail_checks),
                                  sum(c["seconds"] for c in guardrail_checks)))
    report = dict(head=head, dirty=bool(initial or drift), status="failed" if failed else "passed",
                  core_lane="full_core" if full else "focused", selected_suites=selected,
                  changed_path_count=None, changed_base=None, suites=suites, modules=modules,
                  checks=checks, retried=[], new_bytecode_caches=added, new_bytecode_files=changed,
                  bytecode_scan_error=None)
    if guardrail_checks is not None and not full:
        report["selected_suites"] = [*selected, "guardrails"]
        if not selected:
            report["receipt_kind"] = report["core_lane"] = "guardrails_only"
    if preflight:
        report["preflight"] = preflight
    return report
