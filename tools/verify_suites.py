"""Select CORE checks, schedule independent processes and build gate receipts."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time

if os.name == "nt":
    import ctypes
    from ctypes import wintypes

    _kernel = ctypes.WinDLL("kernel32")
    _kernel.CreateJobObjectW.restype = wintypes.HANDLE
    _kernel.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    _kernel.TerminateJobObject.argtypes = (wintypes.HANDLE, wintypes.UINT)
    _kernel.CloseHandle.argtypes = (wintypes.HANDLE,)


CORE = ("rust", "desktop_rust", "desktop_frontend", "docs", "python", "web_node")
# Python tests invoke Cargo and depend on binaries built by the Rust checks.
CARGO_GROUP = ("rust", "desktop_rust", "python")
SUITES = {
    "core": CORE,
    "rust": ("rust",),
    "desktop": ("desktop_rust", "desktop_frontend"),
    "desktop_rust": ("desktop_rust",),
    "desktop_frontend": ("desktop_frontend",),
    "docs": ("docs",),
    "python": ("python",),
    "web": ("web_node",),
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
        requested = {"rust", "desktop", "docs", "python", "web"}
    if "desktop" in requested:
        requested.difference_update(SUITES["desktop"])
    return [name for name in SUITES if name in requested]


def safe_print(line):
    try:
        print(line, end="", flush=True)
    except UnicodeEncodeError:
        enc = sys.stdout.encoding or "ascii"
        print(line.encode(enc, "replace").decode(enc), end="", flush=True)


def windows_job(proc):
    # A launcher may exit while its descendants still have the output pipe.
    # Keep a job handle so timeout cleanup does not need a live parent PID.
    job = _kernel.CreateJobObjectW(None, None)
    if job and not _kernel.AssignProcessToJobObject(job, int(proc._handle)):
        _kernel.CloseHandle(job)
        return None
    return job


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
    except (OSError, subprocess.TimeoutExpired):
        pass
    finally:
        if proc.poll() is None:
            proc.kill()


@contextmanager
def watchdog(proc, deadline):
    """A blocked readline cannot enforce a deadline. Kill from another thread."""
    expired = threading.Event()
    job = windows_job(proc) if deadline is not None and os.name == "nt" else None

    def expire():
        expired.set()
        stop_tree(proc, job)

    timer = None
    if deadline is not None:
        timer = threading.Timer(max(0, deadline - time.monotonic()), expire)
        timer.start()
    try:
        yield expired
    except BaseException:
        stop_tree(proc, job)
        raise
    finally:
        if timer:
            timer.cancel()
            timer.join()
        if job:
            _kernel.CloseHandle(job)


def execute(names, launch, max_workers):
    """Keep Cargo commands on one worker. Only the caller prints buffered logs."""
    if max_workers == 1 or len(names) == 1:
        return [launch(name, safe_print) for name in names]

    cargo = [name for name in CARGO_GROUP if name in names]
    groups = [[name] for name in names if name not in CARGO_GROUP]
    if cargo:
        groups.insert(0, cargo)

    def run_group(group):
        return {name: launch(name, logs[name].write) for name in group}

    with ExitStack() as stack:
        logs = {name: stack.enter_context(tempfile.TemporaryFile(mode="w+", encoding="utf-8"))
                for name in names}
        pool = stack.enter_context(ThreadPoolExecutor(max_workers=min(max_workers, len(groups))))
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


def totals(checks):
    return {key: sum(check[key] for check in checks) for key in ("ran", "failed", "skipped")}


def module(suite, name, counts, failed, seconds):
    attempt = dict(**counts, status="failed" if failed else "passed", returncode=int(failed),
                   seconds=seconds)
    return dict(**attempt, suite=suite, name=name, attempts=[attempt])


def receipt(selected, checks, *, head, initial, drift, added, changed, preflight, seconds):
    expected = tuple(name for suite in selected for name in SUITES[suite])
    actual = tuple(check["name"] for check in checks)
    complete = actual == expected and all(check.get("executed", True) for check in checks)
    failed = (not complete or bool(drift or added or changed)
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
    report = dict(head=head, dirty=bool(initial or drift), status="failed" if failed else "passed",
                  core_lane="full_core" if full else "focused", selected_suites=selected,
                  changed_path_count=None, changed_base=None, suites=suites, modules=modules,
                  checks=checks, retried=[], new_bytecode_caches=added, new_bytecode_files=changed,
                  bytecode_scan_error=None)
    if preflight:
        report["preflight"] = preflight
    return report
