"""Single-use protocol for the installed, authenticated Qwen managers.

Only the Rust adapter chooses a branch. Never use a generic HTTP client, model
router, lifecycle action on Colab, or a prompt from argv/environment.
"""
import json
import math
import os
import re
from pathlib import Path
import subprocess
import sys
import threading
import time
from datetime import date


def require(ok):
    if not ok:
        raise RuntimeError("unavailable")


def emit(value):
    print(json.dumps(value, separators=(",", ":"), allow_nan=False), flush=True)


def packet(model):
    data = sys.stdin.buffer.read(2049)
    require(0 < len(data) <= 2048)
    body = json.loads(data)
    require(body["model"] == model and body["max_tokens"] == 256 and body["stream"] is False)
    return body


def idle_ledgers(warm):
    for profile in warm.PROFILES.values():
        root = profile["root"]
        if root == warm.ROOT:
            continue
        require(warm._plain_parents(root))
        if not warm._plain_path(root, directory=True):
            continue
        budget = warm._strict_object(root / "budget.json")
        for file in ("status.json", "last-result.json"):
            doc = warm._strict_object(root / file)
            if doc is not None:
                require(budget is not None)
                warm._check_status(doc)
        if budget is None:
            require(not warm._plain_file(root / "api_key.txt"))
            continue
        require(budget["active"] is None)
        yield budget


def _daily_total(today, ledger, receipt, others):
    # The installed stopped-only scan cannot validate a live pool receipt. Only
    # this pinned lease may be ready. Count settled spend across every tier.
    active = ledger["active"]
    require(active["pinned"] is True and receipt["lease_id"] == active["lease_id"]
            and receipt["status"] == "ready")
    total = 0.
    for budget in (ledger, *others):
        require(set(budget) == {"spent", "active", "daily_date", "daily_spent"})
        day = budget["daily_date"]
        require(date.fromisoformat(day).isoformat() == day <= today)
        spent, daily = budget["spent"], budget["daily_spent"]
        require(type(spent) in (int, float) and type(daily) in (int, float)
                and 0 <= daily <= spent and math.isfinite(spent))
        if day == today:
            total += daily
    require(math.isfinite(total))
    return total


def t4():
    import hashlib
    grant = Path(os.environ.get("ORBIS_GRANT_PATH", ""))
    digest = Path(os.environ.get("ORBIS_GRANT_DIGEST_PATH", ""))
    require(grant.is_absolute() and digest.is_absolute())
    try:
        require(hashlib.sha256(grant.read_bytes()).hexdigest() == digest.read_text(encoding="utf-8").strip().lower())
    except (OSError, UnicodeError):
        raise RuntimeError("unavailable") from None
    import qwen4_colab_warm_server as warm
    warm.use_profile("t4-qwen4-abliterated")
    require(warm.HOST == "127.0.0.1" and warm.PORT == 8099 and warm.GPU == "T4")
    require(warm.MODEL == "qwen4-35b-abliterated-ud-iq2-xs")
    root = warm.ROOT
    warm._guard_root(root)
    today = warm._today_utc_date()
    ledger = warm.load_ledger(root)
    active = ledger["active"]
    require(set(ledger) == {"spent", "active", "daily_date", "daily_spent"})
    require(warm.valid_number(ledger["spent"]) and warm.valid_number(ledger["daily_spent"]))
    require(ledger["daily_spent"] <= ledger["spent"])
    cw = warm.bench.cw

    def checked_lock():
        require(not os.path.lexists(warm.MARKER))
        if not warm._plain_file(cw.admission_path()):
            return None
        lock = cw.admission_read()
        require(lock and lock.get("status") in (None, "active") and not lock.get("unverified"))
        return lock

    if active is None:
        checked_lock()
        emit({"ready": False})
        return
    prefix = warm.PROFILE["session_prefix"]
    require(active["session"].startswith(prefix) and active["lock"])
    pooled = "lease_id" in active
    if pooled:
        require(set(active) == {"lease_id", "session", "lock", "job", "pinned",
                                "committed_cu", "rate_ticks", "cu_per_hour"})
        require(active["pinned"] is True and re.fullmatch("[a-f0-9]{32}", active["lease_id"]))
        require(active["session"] == prefix + active["lease_id"])
        require(warm.valid_number(active["committed_cu"]) and active["committed_cu"] > 0)
        require(type(active["rate_ticks"]) is int and active["rate_ticks"] > 0
                and active["cu_per_hour"] == active["rate_ticks"] / 100 <= warm.RATE)
    else:
        require(set(active) == {"session", "lock", "before"})

    def verify():
        lock = checked_lock()
        require(lock)
        require(lock["token"] == active["lock"])
        if pooled:
            # A shared lock cannot prove exclusive monthly headroom. Only accept
            # the pinned, single-runtime pool and bind it to its saved meter.
            require(lock["owner"] == "orbis-pool" and warm.load_ledger(root) == ledger)
            config = warm._strict_object(warm.RUST_TOGGLES_PATH)["provider_pacing"]["colab"]
            require(config.get("max_concurrent_runtimes", 1) == 1)
            baseline = warm._strict_object(root.parent / "colab-pool" / "meter.json")
            require(baseline["lock"] == active["lock"] and "pending" not in baseline)
            before = baseline["balance"]
            receipt = warm._strict_object(root / "status.json")
            last = warm._strict_object(root / "last-result.json")
            if last is not None:
                warm._check_status(last)
            daily = _daily_total(today, ledger, receipt, idle_ledgers(warm))
        else:
            require(lock["session"] == active["session"] and lock["owner"] == prefix.rstrip("-"))
            before = active["before"]
            daily = warm._daily_total(root, today, ledger)
        require(warm._configured_cap(strict=True) == warm.CAP)
        return daily, before

    daily, before = verify()
    require(warm.valid_number(daily) and warm.valid_number(before))
    try:
        status = warm.local_request(root, 8099, "/status")
    except ConnectionRefusedError:
        checked_lock()
        emit({"ready": False})
        return
    if status["status"] != "ready":
        emit({"ready": False})
        return
    require(status["model"] == warm.MODEL)
    require(warm.valid_number(status["estimated_cumulative_cu"]))
    require(status["cap_cu"] == warm.CAP and status["settled_cu"] == ledger["spent"])
    require(status["gpu"]["gpu"] == "Tesla T4" and not status.get("reason"))
    # The global lease is exclusive. Include unsettled runtime cost plus the
    # worst-case occurrence, teardown time, and a whole provider meter tick.
    spent = status["estimated_cumulative_cu"] - ledger["spent"]
    require(math.isfinite(spent) and spent >= 0 and warm.RATE > 0)
    committed = spent + warm.RATE * (240 + warm.RESERVE) / 3600 + 0.01
    if (before <= committed or daily + committed >= warm.CAP
            or pooled and committed >= active["committed_cu"]):
        emit({"ready": False})
        return
    emit(dict(provider="colab", profile=warm.PROFILE_NAME, url="http://127.0.0.1:8099",
              ready=True, busy=False, model=warm.MODEL, gpu=status["gpu"]["gpu"],
              period_id=today[:7], balance_before_cu=before,
              cap_cu=warm.CAP, daily_cu=daily, committed_cu=committed, lease_verified=True))
    body = packet(warm.MODEL)
    require(verify() == (daily, before))
    # Authenticated same-connection challenge, no redirect or auto-start.
    # The manager atomically rejects contention (429) before forwarding.
    try:
        emit(warm.local_request(root, 8099, "/v1/chat/completions", body, timeout=240))
    except warm.GuardError as exc:
        if str(exc) != "Local proxy HTTP 429":
            raise
        emit({"busy": True})


class ResourceHold(Exception):
    pass


class GpuBusy(Exception):
    pass


def heavy_job_count(rows):
    # Count job roots, even when the build or test was started outside Orbis.
    # Keep command lines inside the CIM filter. Only IDs and flags cross the pipe.
    require(isinstance(rows, list) and rows)
    parents = {r["pid"]: r["parent"] for r in rows}
    require(len(parents) == len(rows))
    heavy = {r["pid"] for r in rows if r["heavy"]}
    roots = 0
    for pid in heavy:
        seen = {pid}
        parent = parents[pid]
        while parent and parent in parents:
            require(parent not in seen)
            if parent in heavy:
                break
            seen.add(parent)
            parent = parents[parent]
        else:
            roots += 1
    return roots


def active_heavy_jobs():
    query = r"""
    $ErrorActionPreference = 'Stop'
    $rows = @(Get-CimInstance Win32_Process | ForEach-Object {
        # Cast nullable CIM fields to scalar strings before regex comparisons.
        $heavy = [string] $_.Name -match '^(rustc|cl|msbuild|ninja|cmake|nvcc|ffmpeg|llama-bench)\.exe$' -or
            ([string] $_.Name -match '^cargo.*\.exe$' -and [string] $_.CommandLine -match '\b(build|check|test|clippy|bench|run|rustc)\b') -or
            [string] $_.Name -match '^(pytest|torchrun)\.exe$' -or
            ([string] $_.Name -match '^python[\d.]*\.exe$' -and
                [string] $_.CommandLine -notmatch '\s-c\s' -and
                [string] $_.CommandLine -match '(?:^|[\s\\/"])(verify\.py|pytest|unittest|train\.py|torchrun)(?:["\s]|$)') -or
            ([string] $_.Name -eq 'node.exe' -and
                [string] $_.CommandLine -match '[\\/](vitest|jest|webpack|tsc|vite)(?:[.\\/"\s]|$)|npm-cli\.js"?\s+(run\s+)?(build|test)\b') -or
            ([string] $_.Name -eq 'java.exe' -and [string] $_.CommandLine -match 'GradleWrapperMain|GradleMain') -or
            ([string] $_.Name -eq 'dotnet.exe' -and [string] $_.CommandLine -match '\s(build|test|publish)\b')
        [pscustomobject]@{pid=$_.ProcessId; parent=$_.ParentProcessId; heavy=$heavy}
    })
    ConvertTo-Json -Compress -InputObject $rows
    """
    data = subprocess.check_output(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", query],
        timeout=10, creationflags=subprocess.CREATE_NO_WINDOW)
    return heavy_job_count(json.loads(data))


def check_load(warm):
    try:
        readings = warm.check_ram()
    except RuntimeError as exc:
        # The installed manager raises at 90%. Unknown telemetry still fails.
        if not str(exc).startswith("RAM guard:"):
            raise
        raise ResourceHold from exc
    if max(readings) >= 85:
        raise ResourceHold
    jobs = active_heavy_jobs()
    if jobs >= 2:
        raise GpuBusy


def local():
    try:
        _local()
    except ResourceHold:
        emit({"ready": False})
    except GpuBusy:
        emit({"busy": True})


def _local():
    import qwen4_local_warm_server as warm
    require(warm.HOST == "127.0.0.1" and warm.PORT == 8096 and warm.BACKEND == "colibri")
    require(warm.MODEL == "qwen4-35b-a3b-colibri")
    check_load(warm)
    swap = warm.swap

    def no_eviction(rows, *_):
        if rows or swap.gpu_sample()[1] < 9000:
            raise GpuBusy
        check_load(warm)

    status = warm.status()
    if not status["alive"]:
        # Guard again under the manager's transition lock. A scheduled job may
        # never evict Bonsai or another owner to make room for a cold start.
        swap.release_bonsai = no_eviction
        no_eviction(swap.processes())
        warm.start()
        status = warm.status()
    require(status["alive"] and status["healthy"] and status["model"] == warm.MODEL)
    require(status["port"] == 8096 and warm.check_ready())

    def idle():
        rows = swap.processes()
        require(len(rows) == 1 and rows[0]["ProcessId"] == status["pid"])
        code, health = warm.request("/health", auth=False)
        require(code == 200)
        return swap.colibri_activity(health)[0] == 0

    if not idle():
        emit({"busy": True})
        return
    emit(dict(heavy_jobs=active_heavy_jobs(), provider="qwen4", profile="colibri", url="http://127.0.0.1:8096",
              model=warm.MODEL, ready=True, busy=False, slot=0,
              owner_verified=True, resources_ok=True))
    body = packet(warm.MODEL)
    if not idle():
        emit({"busy": True})
        return
    check_load(warm)

    def monitor():
        while True:
            time.sleep(1)
            try:
                warm.check_ram()  # refuses unknown or >=90% physical or committed
            except Exception:
                os._exit(1)

    threading.Thread(target=monitor, daemon=True).start()
    code, result = warm.request("/v1/chat/completions", body, timeout=240)
    require(code in (200, 429))
    emit(result if code == 200 else {"busy": True})


if __name__ == "__main__":
    # Rust checks the manager file and all directory components before spawn.
    require(Path.cwd() == Path.home() / ".fleet-watch" / "tools")
    sys.path.insert(0, ".")
    {"local": local, "t4": t4}[sys.argv[1]]()
