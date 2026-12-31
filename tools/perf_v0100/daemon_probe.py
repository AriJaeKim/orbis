"""Loopback-only HTTP probe. CPU is percent of one core during requests."""
import hashlib
from http.client import HTTPConnection
import ctypes as ct
from ctypes import wintypes as win
import os
from pathlib import Path
import subprocess
import time

from .paired_stats import digest, percentiles

LIVE = "/v1/live"
PATHS = ("/v1/health", "/v1/status", LIVE, "/v1/backlog?limit=50")


class MemoryCounters(ct.Structure):
    _fields_ = [("cb", win.DWORD), ("faults", win.DWORD), ("peak", ct.c_size_t),
                ("working_set", ct.c_size_t), ("remaining", ct.c_size_t * 6)]


def listener_pid(port):
    table = subprocess.check_output(["netstat.exe", "-ano", "-p", "tcp"], timeout=10)
    addresses = {f"{host}:{port}".encode() for host in ("127.0.0.1", "0.0.0.0")}
    owners = {int(row[4]) for line in table.splitlines() if len(row := line.split()) == 5
              and row[1] in addresses and row[2] == b"0.0.0.0:0"}
    if len(owners) != 1:
        raise ValueError("missing or ambiguous daemon listener")
    return owners.pop()


def snapshot(port):
    """Read the listener's Windows process counters without invoking a shell."""
    if os.name != "nt":
        raise OSError("process sampling requires Windows")
    pid = listener_pid(port)
    kernel = ct.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = win.HANDLE
    query_information = 0x0400
    handle = win.HANDLE(kernel.OpenProcess(query_information, False, pid))
    if not handle:
        raise ct.WinError(ct.get_last_error())
    try:
        path = ct.create_unicode_buffer(32768)
        size = win.DWORD(len(path))
        memory = MemoryCounters()
        memory.cb = ct.sizeof(memory)
        created, exited, system, user = (ct.c_ulonglong() for _ in range(4))
        if not kernel.QueryFullProcessImageNameW(handle, 0, path, ct.byref(size)):
            raise ct.WinError(ct.get_last_error())
        if not kernel.K32GetProcessMemoryInfo(handle, ct.byref(memory), memory.cb):
            raise ct.WinError(ct.get_last_error())
        if not kernel.GetProcessTimes(handle, ct.byref(created), ct.byref(exited),
                                      ct.byref(system), ct.byref(user)):
            raise ct.WinError(ct.get_last_error())
        return {"pid": pid, "started": created.value, "binary": path.value,
                "rss_bytes": memory.working_set, "cpu_s": (system.value + user.value) / 10_000_000,
                "ticks": time.perf_counter_ns(), "hz": 1_000_000_000}
    finally:
        kernel.CloseHandle(handle)


def sample_routes(port, count, token=None):
    if token is not None and (not token or not token.isascii() or not token.isprintable()):
        raise ValueError("invalid probe token format")
    headers = {"Authorization": "Bearer " + token} if token else {}
    samples = {path: [] for path in (*PATHS, LIVE + " 304")}
    for _ in range(count):
        for path in PATHS:
            tag = None
            for expected in ((200, 304) if path == LIVE else (200,)):
                request_headers = headers.copy()
                if expected == 304:
                    if not tag:
                        raise ValueError("missing live ETag")
                    request_headers["If-None-Match"] = tag
                conn = HTTPConnection("127.0.0.1", port, timeout=5)
                try:
                    start = time.perf_counter_ns()
                    conn.request("GET", path, headers=request_headers)
                    response = conn.getresponse()
                    response.read()
                    elapsed = (time.perf_counter_ns() - start) / 1e6
                    if response.status != expected:
                        raise ValueError(f"{path} expected {expected}, received {response.status}")
                    tag = response.getheader("ETag")
                    samples[path if expected == 200 else LIVE + " 304"].append(elapsed)
                finally:
                    conn.close()
    return samples


def probe(port, role, count, token=None):
    if not 1 <= port <= 65535 or count < 1:
        raise ValueError("invalid listener port or sample count")
    before = snapshot(port)
    samples = sample_routes(port, count, token)
    after = snapshot(port)
    if any(before[k] != after[k] for k in ("pid", "started", "binary")):
        raise ValueError("listener changed during probe")
    elapsed = (after["ticks"] - before["ticks"]) / before["hz"]
    with Path(before["binary"]).open("rb") as binary:
        binary_sha = hashlib.file_digest(binary, "sha256").hexdigest()
    return {"declared_role": role, "port": port, "pid": before["pid"],
            "binary_sha256": binary_sha, "rss_bytes": [before["rss_bytes"], after["rss_bytes"]],
            "cpu_percent_one_core": 100 * (after["cpu_s"] - before["cpu_s"]) / elapsed,
            "window_s": elapsed, "samples_ms": samples, "samples_sha256": digest(samples),
            "latency_ms": {key: percentiles(x) for key, x in samples.items()}}
