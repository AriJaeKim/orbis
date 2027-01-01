"""Soak measurements and isolated-primary-only lifecycle checks."""
from contextlib import closing, ExitStack
import ctypes as ct
from ctypes import wintypes as win
from http.client import HTTPConnection, HTTPException
import json
import math
from pathlib import Path
import socket
from statistics import linear_regression
import struct
import time

from tools import rust_live_cutover_smoke as runner

from . import daemon_probe as daemon
from .paired_stats import digest, percentiles

HOUR_S = 3600
SOAK_S = 24 * HOUR_S
ORDINARY_SLOTS = 159  # fw-http-proto MAX_ACTIVE_CONNECTIONS less the ESTOP reserve


def growth(rows):
    steady = [r for r in rows if r["elapsed_s"] >= 2 * HOUR_S]
    if len(steady) < 2:
        return None, None
    hours = [r["elapsed_s"] / HOUR_S for r in steady]
    rss = [r["rss_bytes"] for r in steady]
    return (linear_regression(hours, rss).slope / 2**20,
            100 * (max(rss) - rss[0]) / rss[0])


def sample(pid, port, interval, duration, role=None, state=None):
    if not (math.isfinite(duration) and 0 < interval <= duration and duration / interval <= 1e6):
        raise ValueError("expected positive interval <= duration and at most one million samples")
    if role or port is not None:
        role = role or next((r for r, p in daemon.PORTS.items() if p == port), "iso")
        port, role, state = daemon.resolve(port, role, state)
        owner = daemon.listener_pid(port)
        if pid is not None and pid != owner:
            raise ValueError("PID is not listener")
        pid = owner
        daemon.validate(port, role, state, pid)
    if not pid:
        raise ValueError("specify a PID or listener")
    first = previous = daemon.snapshot(pid=pid)
    rows = []
    while True:
        now = previous if not rows else daemon.snapshot(pid=pid)
        if any(now[key] != first[key] for key in ("pid", "started", "binary")):
            raise ValueError("process changed")
        elapsed = (now["ticks"] - first["ticks"]) / first["hz"]
        delta = (now["ticks"] - previous["ticks"]) / first["hz"]
        cpu = 100 * (now["cpu_s"] - previous["cpu_s"]) / delta if rows else None
        rows.append({"elapsed_s": elapsed, "cpu_percent_one_core": cpu,
                     **{k: now[k] for k in ("rss_bytes", "private_bytes", "handles")}})
        if elapsed >= duration:
            break
        previous = now
        time.sleep(min(interval, duration - elapsed))
    if port is not None and daemon.listener_pid(port) != pid:
        raise ValueError("listener changed")
    slope, percent = growth(rows)
    cpu = 100 * (now["cpu_s"] - first["cpu_s"]) / elapsed
    peak = max(r["rss_bytes"] for r in rows)
    status = "UNTESTED"
    if elapsed >= SOAK_S and slope is not None and role in ("iso", "prod"):
        status = "PASS" if (cpu <= .2 and peak <= 100_000_000 and slope <= 1
                            and percent <= 5) else "FAIL"
    return {"soak_status": status, "status": "FAIL" if status == "FAIL" else "MEASURED",
            "pid": pid, "port": port, "role": role, "elapsed_s": elapsed,
            "cpu_percent_one_core": cpu, "peak_rss_bytes": peak,
            "rss_mib_per_hour_after_2h": slope, "rss_growth_percent_after_2h": percent,
            "samples": rows, "samples_sha256": digest(rows)}


def primary(port, state):
    port, role, state = daemon.resolve(port, "iso", state)
    process = daemon.snapshot(port)
    endpoint = daemon.validate(port, role, state, process["pid"])
    if not endpoint.get("token") or daemon.listener_pid(port) != process["pid"]:
        raise ValueError("missing or changed isolated primary")
    headers = daemon.auth_headers(endpoint["token"])
    code, reply, *_ = request(port, headers, "GET", "/v1/estop")
    if code != 200 or reply.get("corrupt") is not False:
        raise ValueError("isolated operator endpoint not verified")
    return state, process, headers


IO_TIMEOUT_S = 5
READBACK_WAIT_S = 1
READBACK_POLL_S = 0.01
RESET_ON_CLOSE = struct.pack("hh", 1, 0)  # Windows LINGER: on, 0 s


def connect(port):
    # On Windows a connect with a timeout can wait for a 15.6 ms timer tick. 159 of those
    # outlast the daemon's 500 ms header deadline, so the first slots expire during the fill.
    conn = HTTPConnection("127.0.0.1", port, timeout=None)
    conn.connect()
    conn.sock.settimeout(IO_TIMEOUT_S)
    return conn


def hold_slot(port):
    conn = connect(port)
    # 100 fills would otherwise leave about 16,000 ports in TIME_WAIT and exhaust the range.
    conn.sock.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, RESET_ON_CLOSE)
    return conn


def request(port, headers, method, path, body=None):
    start = time.perf_counter_ns()
    with closing(connect(port)) as conn:
        conn.request(method, path, body=body, headers=headers)
        response = conn.getresponse()
        admitted = time.perf_counter_ns()
        raw = response.read()
        end = time.perf_counter_ns()
        data = json.loads(raw)
        if not isinstance(data, dict):
            raise ValueError("expected JSON object")
        return response.status, data, (admitted - start) / 1e6, (end - start) / 1e6


MAX_FILL_RETRIES = 2
FILL_RETRY_DELAY_S = 0.1


def connection_limited(code, reply):
    error = reply.get("error")
    return code == 503 and isinstance(error, dict) and error.get("code") == "too_many_connections"


def prove_saturated(port, headers, sample, when):
    code, reply, *_ = request(port, headers, "GET", "/v1/status")
    sample[f"{when}_probe_status"] = code
    if not connection_limited(code, reply):
        raise ValueError(f"ordinary connection saturation not proven {when} delivery (HTTP {code})")


def saturate(port, headers, reason, sample):
    for attempt in range(MAX_FILL_RETRIES + 1):
        sample["fill_retries"] = attempt
        with ExitStack() as stack:
            try:
                start = time.perf_counter_ns()
                for _ in range(ORDINARY_SLOTS):
                    stack.enter_context(closing(hold_slot(port)))
                sample["fill_ms"] = (time.perf_counter_ns() - start) / 1e6
                prove_saturated(port, headers, sample, "before")
            except (OSError, HTTPException, ValueError):
                if attempt == MAX_FILL_RETRIES:
                    raise
            else:
                # Delivery is irreversible. Only pool preparation can be retried.
                result = deliver_estop(port, headers, reason)
                prove_saturated(port, headers, sample, "after")
                return result
        time.sleep(FILL_RETRY_DELAY_S)


def readback(port, headers):
    deadline = time.monotonic() + READBACK_WAIT_S
    while True:
        code, reply, *_ = request(port, headers, "GET", "/v1/estop")
        if not connection_limited(code, reply) or time.monotonic() >= deadline:
            return code, reply
        time.sleep(READBACK_POLL_S)


def deliver_estop(port, headers, reason):
    code, reply, admit, total = request(
        port, {**headers, "Content-Type": "application/json"}, "POST", "/v1/estop",
        json.dumps({"reason": reason}))
    if code != 200 or reply.get("active") is not True or reply.get("reason") != reason:
        raise ValueError("ESTOP not acknowledged")
    return admit, total


def estop(port, count, state=None):
    if not 1 <= count <= 100:
        raise ValueError("expected 1..100 deliveries")
    state, process, headers = primary(port, state)
    deliveries = []
    retries = 0
    for index in range(count):
        reason = f"perf-{time.monotonic_ns()}-{index}"
        sample = {}
        try:
            admit, total = saturate(port, headers, reason, sample)
            code, reply = readback(port, headers)
            if (code != 200 or reply.get("active") is not True or reply.get("corrupt") is not False
                    or reply.get("reason") != reason):
                raise ValueError("ESTOP readback mismatch")
            deliveries.append({**sample, "admission_upper_ms": admit, "delivery_ms": total})
            retries += sample["fill_retries"]
        except (OSError, HTTPException, ValueError) as exc:
            return {"status": "FAIL", "error": str(exc), "delivered": len(deliveries),
                    "fill_retries": retries + sample["fill_retries"],
                    "failed_sample": sample, "samples": deliveries}
    if daemon.listener_pid(port) != process["pid"]:
        raise ValueError("listener changed")
    admission = percentiles([d["admission_upper_ms"] for d in deliveries])
    delivery = percentiles([d["delivery_ms"] for d in deliveries])
    passed = count == 100 and admission["p99"] <= 15 and delivery["p95"] <= 100
    return {"status": "PASS" if passed else "FAIL", "delivered": len(deliveries),
            "admission_upper_ms": admission, "delivery_ms": delivery, "role": "iso",
            "port": port, "fill_retries": retries, "samples": deliveries,
            "samples_sha256": digest(deliveries)}


def stop_and_wait(exe, state, pid):
    kernel = ct.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = win.HANDLE
    handle = win.HANDLE(kernel.OpenProcess(0x00100000, False, pid))  # SYNCHRONIZE
    if not handle:
        raise ct.WinError(ct.get_last_error())
    try:
        start = time.perf_counter()
        code, _ = runner._run([str(exe), "--stop", "--state-dir", str(state)], b"",
                              runner.child_env(str(state.parent)), state.parent, timeout_s=15)
        if code:
            raise ValueError(f"graceful stop exited {code}")
        if kernel.WaitForSingleObject(handle, 5000) != 0:
            raise ValueError("primary did not exit")
        return time.perf_counter() - start
    finally:
        kernel.CloseHandle(handle)


def shutdown(exe, port, state=None):
    state, process, _ = primary(port, state)
    exe = Path(exe).resolve(strict=True)
    if exe != Path(process["binary"]).resolve(strict=True):
        raise ValueError("executable mismatch")
    elapsed = stop_and_wait(exe, state, process["pid"])
    return {"shutdown_s": elapsed, "status": "PASS" if elapsed <= 2 else "FAIL",
            "role": "iso", "port": port, "pid": process["pid"]}
