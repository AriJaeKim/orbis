"""Daemon-embedded adapter for the installed warm server. Only the daemon supplies arguments."""
import contextlib
from pathlib import Path
import math
import os
import re
import secrets
import subprocess
import sys
import tempfile
import threading
import time
import uuid

STANDING = "t4-qwen4-abliterated"
STANDING_PORT = 8099
TEARDOWN_POLL_MAX_ATTEMPTS = 280
ERROR_STDERR_MAX_BYTES = 2048
METER_TRIES = 6
MAX_RATE_TICKS = 2000  # account-wide hundredths of a compute unit per hour
TRANSITION_TIMEOUT_S = 480


def require(ok):
    if not ok:
        raise ValueError("Colab ownership, roster or budget unverified")


def meter(pilot):
    roster = pilot.colab("sessions", timeout=15).stdout.strip()
    names = set()
    if roster != "[colab] No active sessions found on server.":
        require(roster)
        for line in roster.splitlines():
            match = re.fullmatch(r"\[([\w-]+)\] \S+ \| Hardware: [^|]+ \| Shape: [^|]+ \| Variant: \w+", line)
            require(match and match[1] not in names)
            names.add(match[1])
    usage = pilot.colab("usage", timeout=15).stdout.strip()
    match = re.fullmatch(r"Current balance: (\d+\.\d{2}) compute units\s+"
                         r"Usage rate: (\d+)\.(\d{2})/hr\s+Active assignments: (\d+)", usage)
    require(match and int(match[4]) == len(names) and math.isfinite(float(match[1])))
    return names, int(match[2]) * 100 + int(match[3]), float(match[1])


def verify(pilot, members):
    """Prove the exact survivor set AND rate. Count and absence alone are insufficient."""
    require(all("rate_ticks" in a for a in members.values()))
    expected = {a["session"] for a in members.values()}
    rate = sum(a["rate_ticks"] for a in members.values())
    for attempt in range(METER_TRIES):
        names, ticks, balance = meter(pilot)
        require(ticks <= MAX_RATE_TICKS)
        if names == expected and ticks == rate and len(names) == len(members):
            return balance
        if attempt + 1 < METER_TRIES:
            time.sleep(3)
    raise ValueError("Roster or CU rate mismatch")


def totals(w, day):
    daily = reserved = 0.
    members = {}
    for name, profile in w.PROFILES.items():
        root = profile["root"]
        if not w._plain_parents(root) or not w._plain_path(root, directory=True):
            continue
        ledger = w._strict_object(root / "budget.json")
        docs = [w._strict_object(root / file) for file in ("status.json", "last-result.json")]
        if ledger is None:
            require(not any(doc is not None for doc in docs) and not w._plain_file(root / "api_key.txt"))
            continue
        require(set(ledger) == {"spent", "active", "daily_date", "daily_spent"}
                and w.valid_number(ledger["spent"]) and w.valid_number(ledger["daily_spent"])
                and w.date.fromisoformat(ledger["daily_date"]).isoformat() == ledger["daily_date"] <= day)
        if ledger["daily_date"] == day:
            daily += ledger["daily_spent"]
        a = ledger["active"]
        if a is None:
            for doc in docs:
                if doc is not None:
                    w._check_status(doc)
            continue
        require(a["session"] == profile["session_prefix"] + a["lease_id"]
                and re.fullmatch("[a-f0-9]{32}", a["lease_id"])
                and w.valid_number(a["committed_cu"]) and a["committed_cu"] > 0
                and (("rate_ticks" not in a and "cu_per_hour" not in a)
                     or (type(a.get("rate_ticks")) is int and a["rate_ticks"] > 0
                         and a.get("cu_per_hour") == a["rate_ticks"] / 100)))
        members[name] = a
        reserved += a["committed_cu"]
    require(math.isfinite(daily + reserved))
    return daily, reserved, members


@contextlib.contextmanager
def transition(w):
    # Long CLI operations must not block another runtime's independent watchdog.
    folder = w.ROOT.parent / "colab-pool"
    require(w._plain_parents(folder))
    w._plain_path(folder, directory=True)
    until = time.monotonic() + TRANSITION_TIMEOUT_S
    with contextlib.ExitStack() as stack:
        while True:
            try:
                stack.enter_context(w.service_lock(folder))
                break
            except OSError:
                require(time.monotonic() < until)
                time.sleep(.5)
        yield folder / "meter.json"


def settings(w, cap, limit, runtime_cap, default_cap):
    w._require_daily_cap(cap)
    config = w._strict_object(w.RUST_TOGGLES_PATH)["provider_pacing"]["colab"]
    override = config.get("per_runtime_cu_cap")
    if override is None:
        require(runtime_cap == default_cap)
    else:
        require(type(override) in (float, int) and override == runtime_cap)
    require(config["daily_cu_cap"] == cap and config.get("max_concurrent_runtimes", 1) == limit
            and 1 <= limit <= 5 and 1 <= runtime_cap <= 3000
            and not w._plain_file(w.MARKER))


def install(w, cap, limit, job, runtime_cap, default_cap):
    """Use the existing server, authenticated tunnel, setup, remote watchdog and idle timer."""
    def check_rate(members):
        # RATE is the warm profile's worst-case hourly rate, not a CU reservation.
        require(type(w.RATE) in (float, int) and 0 < w.RATE <= 20)
        require(sum(a["rate_ticks"] for a in members.values())
                + math.ceil(w.RATE * 100) <= MAX_RATE_TICKS)

    class LeaseHandler(w.Handler):
        def do_POST(self):
            if self.path.startswith("/stop"):
                if not secrets.compare_digest(self.headers.get("Authorization", "").encode(),
                                              ("Bearer " + self.server.key).encode()):
                    self.close_connection = True
                    return self.reply(401, {"error": "Unauthorized"})
                lease = getattr(self.server.warm, "lease", None)
                if not lease or self.path != "/stop/" + lease or w.PORT == STANDING_PORT:
                    self.close_connection = True
                    return self.reply(409, {"error": "Pinned or stale lease"})
                self.path = "/stop"
            elif w._plain_file(w.MARKER):
                self.close_connection = True
                return self.reply(409, {"error": "Colab teardown unverified"})
            self.dispatch()

    class Transport(w.Colab):
        def owned(self):
            a = w._strict_object(w.ROOT / "budget.json")["active"]
            require(a["session"] == self.pilot.NAME and a["lock"] == self.lock
                    and self.cw.admission_owned(self.lock))

    class Warm(w.Warm):
        def publish(self):
            doc = self.status()
            doc.update(lease_id=self.lease, busy=self.busy, server_pid=os.getpid())
            w._save_json(self.root / "status.json", doc)
            if self.phase == "ready":
                with contextlib.suppress(OSError):
                    (self.root / "last-error.txt").unlink(missing_ok=True)

        def reserve(self):
            t = self.transport
            with transition(w) as path:
                settings(w, cap, limit, runtime_cap, default_cap)
                self.budget_day = w._today_utc_date()
                daily, reserved, members = totals(w, self.budget_day)
                require(w.PROFILE_NAME not in members and len(members) < limit)
                require(all("rate_ticks" in a for a in members.values()))
                check_rate(members)
                require(w.load_ledger(self.root) == self.ledger and self.ledger["active"] is None)
                if members:
                    baseline = w._strict_object(path)
                    require("pending" not in baseline)
                    t.lock = baseline["lock"]
                    require(t.cw.admission_owned(t.lock) and all(a["lock"] == t.lock for a in members.values()))
                else:
                    t.lock = t.cw.admission_acquire("orbis-pool")
                try:
                    balance = verify(t.pilot, members)
                    if not members:
                        w._save_json(path, dict(lock=t.lock, balance=balance))
                    else:
                        require(balance <= baseline["balance"])
                    share = min(runtime_cap, (cap - daily - reserved) / (limit - len(members)), balance - reserved)
                    self.daily_total = cap - share
                    self.began, self.started_utc = self.clock(), self.wall()
                    self.deadline = self.began + self.allowance()
                    require(self.remaining() > w.ALLOC_TIMEOUT + w.METER_TIMEOUT + w.SAMPLE)
                    require(self.phase == "starting")
                    self.launch_uncertain = False
                    self.launched = False
                    self.rejected = False
                    self.lease = uuid.uuid4().hex
                    t.pilot.NAME = w.PROFILE["session_prefix"] + self.lease
                    a = dict(lease_id=self.lease, session=t.pilot.NAME, lock=t.lock, job=job,
                             pinned=w.PROFILE_NAME == STANDING, committed_cu=share)
                    pending = dict(self.ledger, active=a)
                    w.save_ledger(self.root, pending)
                    self.ledger = pending
                    self.publish()
                    settings(w, cap, limit, runtime_cap, default_cap)
                    require(self.budget_day == w._today_utc_date())
                    def recheck():
                        verify(t.pilot, members)
                        check_rate(members)
                        settings(w, cap, limit, runtime_cap, default_cap)
                        require(self.phase == "starting" and self.budget_day == w._today_utc_date()
                                and self.remaining() > w.ALLOC_TIMEOUT + w.METER_TIMEOUT + w.SAMPLE)
                        self.launch_uncertain = True

                    try:
                        result = t.allocate(before_launch=recheck)
                        if isinstance(result, subprocess.CompletedProcess):
                            result.check_returncode()
                    except subprocess.CalledProcessError:
                        # The CLI may fail after creating the remote session.
                        self.rejected = True
                        raise
                    except (FileNotFoundError, PermissionError):
                        self.launch_uncertain = False
                        raise
                    self.launch_uncertain = False
                    self.launched = True
                    for attempt in range(METER_TRIES):
                        names, ticks, _ = meter(t.pilot)
                        require(names == {x["session"] for x in members.values()} | {t.pilot.NAME})
                        require(ticks <= MAX_RATE_TICKS)
                        rate = ticks - sum(x["rate_ticks"] for x in members.values())
                        if rate or attempt + 1 == METER_TRIES:
                            break
                        time.sleep(3)
                    require(0 < rate <= w.RATE * 100)
                    confirmed = dict(self.ledger, active=dict(a, rate_ticks=rate, cu_per_hour=rate / 100))
                    w.save_ledger(self.root, confirmed)
                    self.ledger = confirmed
                except BaseException:
                    if not members and self.ledger["active"] is None:
                        t.release()
                    raise

        def settle(self):
            try:
                self.settle_owned()
            except BaseException:
                # Retain admission and persist uncertainty even if the ledger was
                # already replaced. Only the explicit idle-verified clear removes it.
                if not w._plain_file(w.MARKER):
                    w._save_json(w.MARKER, {"status": "unverified"})
                raise

        def settle_owned(self):
            t = self.transport
            with transition(w) as path:
                t.owned()
                baseline = w._strict_object(path)
                require(baseline["lock"] == t.lock)
                # The owned name is generated, never supplied by an HTTP caller.
                a = self.ledger["active"]
                require(t.pilot.NAME == w.PROFILE["session_prefix"] + self.lease)
                # A timed-out launch can still appear later. Only retire that lease
                # after observing its unique session and proving its removal.
                if self.launch_uncertain:
                    self.launched = t.pilot.NAME in meter(t.pilot)[0]
                    require(self.launched or self.rejected)
                    self.launch_uncertain = False
                if self.launched:
                    t.pilot.colab("stop", "--session", t.pilot.NAME, timeout=30, check=False)
                _, _, members = totals(w, w._today_utc_date())
                require(members.pop(w.PROFILE_NAME) == a)
                end = verify(t.pilot, members)
                require("pending" not in baseline and 0 <= end <= baseline["balance"])
                # Settle the account delta ONCE per interval, never once per overlapping job.
                delta = baseline["balance"] - end
                # Carry any excess into the survivors' still-reserved interval.
                charge = min(delta, a["committed_cu"]) if members else delta
                settled = w._settled_ledger(self.ledger, charge)
                # Journal the exact debit before clearing active. Recovery can tell which
                # side of the atomic ledger replacement survived a crash.
                pending = dict(directory=self.root.name, lease_id=self.lease,
                               spent=settled["spent"], charge=charge)
                w._save_json(path, dict(baseline, pending=pending))
                w.save_ledger(self.root, settled)
                w._save_json(path, dict(lock=t.lock, balance=baseline["balance"] - charge))
                self.ledger = settled
                self.phase = "stopped"
                doc = dict(self.status(), lease_id=self.lease, teardown_verified=True,
                           target_assignments=0, target_cu_per_hour=0.)
                w._save_json(self.root / "status.json", doc)
                if not members:
                    t.release()
                w._write_colab_balance(end)

        def sample(self):
            self.transport.owned()
            # Never infer a worker's rate while the roster is changing.
            with transition(w) as path:
                daily, reserved, members = totals(w, w._today_utc_date())
                baseline = w._strict_object(path)
                # Pending leases still consume slots and CU. Only an exact match
                # to the confirmed roster and rate can keep survivors running.
                confirmed = {k: a for k, a in members.items() if "rate_ticks" in a}
                balance = verify(self.transport.pilot, confirmed)
                require("pending" not in baseline and balance <= baseline["balance"] and balance > 0
                        and baseline["balance"] - balance <= reserved
                        and daily + reserved <= w._configured_cap(strict=True) + 1e-8)
                w._write_colab_balance(balance)

        def run(self, expected_daily_cap=None):
            self.lease = None
            try:
                self.reserve()
                threading.Thread(target=self.metering, daemon=True).start()
                threading.Thread(target=self.setup, daemon=True).start()
                with self.changed:
                    while self.phase in ("starting", "ready"):
                        if w.PROFILE_NAME == STANDING:
                            self.idle_at = math.inf
                        self.enforce()
                        self.publish()
                        self.changed.wait(w.SAMPLE)
            finally:
                self.stop("Service shutting down")
                if self.lease and self.ledger["active"]:
                    self.phase = "unverified"
                    self.publish()
                    self.settle()

    w.Colab, w.Warm, w.Handler = Transport, Warm, LeaseHandler


def warm_server(script):
    path = Path(script)
    require(path == Path.home() / ".fleet-watch" / "tools" / "qwen4_colab_warm_server.py")
    require(Path.cwd() == path.parent)
    sys.path.insert(0, ".")
    import qwen4_colab_warm_server as w
    require(Path(w.__file__) == path)
    return w


def main(script, action, profile, cap, limit, label, runtime_cap, default_cap):
    w = warm_server(script)
    w.use_profile(profile)
    w._guard_root(w.ROOT)
    receipt = w.ROOT / "status.json"
    if action == "stop":
        require(profile != STANDING and w.PORT != STANDING_PORT)
        a = w._strict_object(w.ROOT / "budget.json")["active"]
        require(a["lease_id"] == label and a["pinned"] is False)
        w.local_request(w.ROOT, w.PORT, "/stop/" + label, {})
        for _ in range(TEARDOWN_POLL_MAX_ATTEMPTS):
            doc = w._strict_object(receipt)
            if doc and doc.get("teardown_verified") is True and doc["lease_id"] == label:
                require(doc.get("status") == "stopped"
                        and type(doc["target_assignments"]) is int and doc["target_assignments"] == 0
                        and type(doc["target_cu_per_hour"]) in (int, float) and doc["target_cu_per_hour"] == 0)
                return
            time.sleep(1)
        raise ValueError("Unverified teardown")
    settings(w, float(cap), int(limit), float(runtime_cap), float(default_cap))
    require(action == "start")
    install(w, float(cap), int(limit), label, float(runtime_cap), float(default_cap))
    w.serve(w.ROOT, w.PORT)


def report_error(exc):
    if isinstance(exc, subprocess.CalledProcessError):
        # Avoid echoing argv. Prefer the provider diagnostic, even for binary stderr.
        reason = (exc.stderr or "")[:ERROR_STDERR_MAX_BYTES]
        if isinstance(reason, bytes):
            reason = reason.decode("utf8", errors="replace")
        message = f"exit {exc.returncode} {reason}"
    else:
        message = str(exc)
    message = " ".join(message.split())
    message = re.sub(r"(?i)https?://\S+|(?:bearer|basic|auth(?:orization)?|password|passwd|pwd|secret|token|key|credentials?|cookie)\b.*",
                     "[redacted]", message)
    detail = f"{type(exc).__name__}: {message}"[:240]
    print(detail, file=sys.stderr)
    w = sys.modules.get("qwen4_colab_warm_server")
    if w and len(sys.argv) > 3 and getattr(w, "PROFILE_NAME", None) == sys.argv[3]:
        with contextlib.suppress(Exception):
            w._guard_root(w.ROOT)
            path = w.ROOT / "last-error.txt"
            tmp = tempfile.NamedTemporaryFile(mode="w", dir=w.ROOT, encoding="utf8", delete=False)
            try:
                with tmp:
                    tmp.write(detail)
                os.replace(tmp.name, path)
            except Exception:
                os.unlink(tmp.name)
                raise


def check_sessions():
    # Use the same pilot (and its venv) as allocation. No other runtime may be billing.
    w = warm_server(Path.cwd() / "qwen4_colab_warm_server.py")
    live, ticks, balance = meter(w.Colab().pilot)
    # A crash after the last ledger write can leave only an unverified receipt.
    require(not live and ticks == 0)
    return balance


if __name__ == "__main__":
    try:
        if sys.argv[1] == "check-sessions":
            print(check_sessions())
        else:
            main(*sys.argv[1:])
    except Exception as exc:
        report_error(exc)
        sys.exit(1)
