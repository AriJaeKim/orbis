"""Loopback-only HTTP probe. CPU is percent of one core during requests."""
import hashlib
from http.client import HTTPConnection
import ctypes as ct
from ctypes import wintypes as win
import json
import os
from contextlib import closing
from pathlib import Path
import subprocess
import time

from . import fixture
from .paired_stats import digest, percentiles

LIVE = "/v1/live"
PATHS = ("/v1/health", "/v1/status", LIVE, "/v1/backlog?limit=50")


class MemoryCounters(ct.Structure):
    _fields_ = [("cb", win.DWORD), ("faults", win.DWORD), ("peak", ct.c_size_t),
                ("working_set", ct.c_size_t), ("quotas", ct.c_size_t * 4),
                ("pagefile_usage", ct.c_size_t), ("peak_pagefile", ct.c_size_t)]


def listener_pid(port):
    table = subprocess.check_output(["netstat.exe", "-ano", "-p", "tcp"], timeout=10)
    addresses = {f"{host}:{port}".encode() for host in ("127.0.0.1", "0.0.0.0")}
    owners = {int(row[4]) for line in table.splitlines() if len(row := line.split()) == 5
              and row[1] in addresses and row[2] == b"0.0.0.0:0"}
    if len(owners) != 1:
        raise ValueError("missing or ambiguous daemon listener")
    return owners.pop()


def snapshot(port=None, *, pid=None):
    """Read the listener's Windows process counters without invoking a shell."""
    if os.name != "nt":
        raise OSError("process sampling requires Windows")
    if port is not None:
        pid = listener_pid(port)
    if not pid or not 0 < pid < 2**32:
        raise ValueError("invalid PID")
    kernel = ct.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = win.HANDLE
    query_information = 0x1000  # PROCESS_QUERY_LIMITED_INFORMATION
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
        handles = win.DWORD()
        if not kernel.GetProcessHandleCount(handle, ct.byref(handles)):
            raise ct.WinError(ct.get_last_error())
        return {"handles": handles.value, "private_bytes": memory.pagefile_usage,
                "pid": pid, "started": created.value, "binary": path.value,
                "rss_bytes": memory.working_set, "cpu_s": (system.value + user.value) / 10_000_000,
                "ticks": time.perf_counter_ns(), "hz": 1_000_000_000}
    finally:
        kernel.CloseHandle(handle)


PORTS = {"dev": 39280, "prod": 39180}
RESERVED = {*PORTS.values(), 8444, 8447}


def resolve(port, role, state=None):
    if role == "isolated-primary":
        role = "iso"
    if role == "iso":
        if not port or not 1024 <= port <= 65535 or port in RESERVED:
            raise ValueError("isolated primary requires a dedicated high port")
        state = fixture.verify(state or os.environ.get("ORBIS_PERF_STATE_DIR", ""))
    elif role in PORTS:
        if port is not None and port != PORTS[role]:
            raise ValueError("port contradicts role")
        port = PORTS[role]
        if state is not None and Path(state).resolve() != fixture.SHARED.resolve():
            raise ValueError("state contradicts role")
        state = fixture.SHARED
    else:
        raise ValueError("unknown role")
    return port, role, state


def validate(port, role, state, pid):
    descriptor = "local-api.staging.json" if role == "dev" else "local-api.json"
    endpoint = json.loads(fixture.regular(state / descriptor))
    if not isinstance(endpoint, dict) or endpoint.get("http_port") != port:
        raise ValueError("listener does not match state descriptor")
    if role == "iso":
        status = json.loads(fixture.regular(state / "status.json"))
        if not isinstance(status, dict) or status.get("pid") != pid:
            raise ValueError("fixture PID mismatch")
    with closing(HTTPConnection("127.0.0.1", port, timeout=5)) as conn:
        conn.request("GET", "/v1/health")
        response = conn.getresponse()
        health = json.loads(response.read())
    expected = "staging" if role == "dev" else "production"
    if (response.status != 200 or not isinstance(health, dict) or health.get("ok") is not True
            or health.get("environment") != expected):
        raise ValueError("health environment mismatch")
    return endpoint


def auth_headers(token):
    if token is not None and (not isinstance(token, str) or not token
                              or not token.isascii() or not token.isprintable()):
        raise ValueError("invalid probe token format")
    return {"Authorization": "Bearer " + token} if token else {}


def sample_routes(port, count, token=None, warmup=0, keep_alive=False, on_start=None):
    headers = auth_headers(token)
    if count < 1 or warmup < 0:
        raise ValueError("invalid sample count")
    if keep_alive:
        headers["Connection"] = "keep-alive"
    samples = {path: [] for path in (*PATHS, LIVE + " 304")}
    with closing(HTTPConnection("127.0.0.1", port, timeout=5)) as conn:
        for i in range(-warmup, count):
            if i == 0 and on_start:
                on_start()
            for path in PATHS:
                tag = None
                for expected in ((200, 304) if path == LIVE else (200,)):
                    request_headers = headers.copy()
                    if expected == 304:
                        if not tag:
                            raise ValueError("missing live ETag")
                        request_headers["If-None-Match"] = tag
                    try:
                        start = time.perf_counter_ns()
                        conn.request("GET", path, headers=request_headers)
                        response = conn.getresponse()
                        response.read()
                        elapsed = (time.perf_counter_ns() - start) / 1e6
                        if response.status != expected:
                            raise ValueError(f"{path} expected {expected}, received {response.status}")
                        tag = response.getheader("ETag")
                        if i >= 0:
                            samples[path if expected == 200 else LIVE + " 304"].append(elapsed)
                    finally:
                        if not keep_alive:
                            conn.close()
    return samples


def probe(port, role, count, token=None, state=None, warmup=0, keep_alive=False):
    port, role, state = resolve(port, role, state)
    if not 1 <= port <= 65535 or count < 1 or warmup < 0:
        raise ValueError("invalid listener port or sample count")
    pid = listener_pid(port)
    endpoint = validate(port, role, state, pid)
    if role == "iso":
        token = endpoint["token"]
    before = {}

    def begin():
        before.update(snapshot(pid=pid))

    samples = sample_routes(port, count, token, warmup, keep_alive, begin)
    after = snapshot(port)
    if any(before[k] != after[k] for k in ("pid", "started", "binary")):
        raise ValueError("listener changed during probe")
    elapsed = (after["ticks"] - before["ticks"]) / before["hz"]
    with Path(before["binary"]).open("rb") as binary:
        binary_sha = hashlib.file_digest(binary, "sha256").hexdigest()
    latency = {key: percentiles(x) for key, x in samples.items()}
    return {"status": "PASS" if all(x["p95"] < 5 for x in latency.values()) else "FAIL",
            "warmup": warmup, "keep_alive": keep_alive, "declared_role": role, "port": port, "pid": before["pid"],
            "binary_sha256": binary_sha, "rss_bytes": [before["rss_bytes"], after["rss_bytes"]],
            "cpu_percent_one_core": 100 * (after["cpu_s"] - before["cpu_s"]) / elapsed,
            "window_s": elapsed, "samples_ms": samples, "samples_sha256": digest(samples),
            "latency_ms": latency}
