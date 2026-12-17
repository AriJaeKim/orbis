"""Synthetic provider and ledgers. Never import the installed warm server or invoke its CLI."""
import contextlib
import datetime
import sys
import json
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

SOURCE = Path(__file__).resolve().parents[1] / "rust/crates/fw-daemon/src/colab_routes/controller/pool.py"
with patch.object(sys, "path", [str(SOURCE.parent), *sys.path]):
    import pool


class Provider:
    def __init__(self):
        self.sessions = {}
        self.stops = []
        self.lock = None
        self.balance = 200.
        self.extra_ticks = 0

    def colab(self, action, *args, **kwargs):
        if action == "stop":
            assert args[0] == "--session"
            self.stops.append(args[1])
            self.sessions.pop(args[1], None)
            return
        if action == "sessions":
            text = "\n".join(f"[{name}] abc | Hardware: T4 | Shape: Standard | Variant: GPU"
                             for name in self.sessions) or "[colab] No active sessions found on server."
        elif action == "usage":
            rate = (sum(self.sessions.values()) + self.extra_ticks) / 100
            text = (f"Current balance: {self.balance:.2f} compute units\nUsage rate: {rate:.2f}/hr\n"
                    f"Active assignments: {len(self.sessions)}")
        else:
            raise AssertionError(action)
        return SimpleNamespace(stdout=text)

    def admission_acquire(self, owner):
        assert self.lock is None
        self.lock = "test-only"
        return self.lock

    def admission_owned(self, lock):
        return self.lock == lock


def put(path, data):
    path.write_text(json.dumps(data), encoding="utf8")


def read(path):
    return json.loads(path.read_text(encoding="utf8")) if path.exists() else None


def fake_runner(root, provider, profile, rate):
    profiles = {name: dict(root=root / name, session_prefix=name + "-")
                for name in [pool.STANDING, "l4-abliterated", "a100-abliterated"]}
    folder = profiles[profile]["root"]
    folder.mkdir()
    day = "2026-12-17"
    put(folder / "budget.json", dict(spent=0, daily_spent=0, daily_date=day, active=None))
    put(root / "settings", dict(provider_pacing=dict(colab=dict(daily_cu_cap=100., max_concurrent_runtimes=2))))

    class Transport:
        def __init__(self):
            self.cw = provider
            self.pilot = SimpleNamespace(colab=provider.colab)

        def allocate(self, before_launch):
            self.owned()
            before_launch()
            provider.sessions[self.pilot.NAME] = rate

        def release(self):
            provider.lock = None

    class Warm:
        def __init__(self, transport):
            self.root = folder
            self.transport = transport
            self.ledger = read(folder / "budget.json")
            self.clock = self.wall = lambda: 1.
            self.allowance = self.remaining = lambda: 600
            self.busy = False
            self.phase = "starting"

        def status(self):
            return {"status": self.phase}

    def settle(prev, charge):
        return dict(prev, spent=prev["spent"] + charge, daily_spent=prev["daily_spent"] + charge, active=None)

    w = SimpleNamespace(ROOT=folder, PROFILE_NAME=profile, PROFILE=profiles[profile], PROFILES=profiles,
                        RUST_TOGGLES_PATH=root / "settings", MARKER=root / "unknown",
                        Handler=object, Warm=Warm, Colab=Transport, date=datetime.date,
                        ALLOC_TIMEOUT=300, METER_TIMEOUT=15, SAMPLE=5, RATE=10,
                        _configured_cap=lambda strict: 100., _today_utc_date=lambda: day, _require_daily_cap=lambda cap: None,
                        _plain_parents=lambda p: True, _plain_path=lambda p, **kw: p.exists(),
                        _plain_file=Path.is_file, _strict_object=read, _save_json=put,
                        _settled_ledger=settle, _write_colab_balance=lambda _: None,
                        _check_status=lambda doc: None, valid_number=lambda v: v >= 0,
                        load_ledger=lambda p: read(p / "budget.json"),
                        save_ledger=lambda p, data: put(p / "budget.json", data),
                        service_lock=lambda p: contextlib.nullcontext(p.mkdir(exist_ok=True)))
    pool.install(w, 100., 2, "build")
    return w.Warm(w.Colab())


class PoolTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.api = Provider()
        self.pin = fake_runner(self.root, self.api, pool.STANDING, 132)
        self.worker = fake_runner(self.root, self.api, "l4-abliterated", 250)
        self.pin.reserve()
        self.worker.reserve()

    def test_isolated_stop_and_meter_delta(self):
        self.api.balance -= 3
        self.worker.settle()
        self.assertEqual(self.api.stops, [self.worker.transport.pilot.NAME])
        self.assertEqual(self.api.sessions, {self.pin.transport.pilot.NAME: 132})
        self.assertEqual(self.worker.ledger["spent"], 3)
        self.assertEqual(self.worker.ledger["active"], None)
        self.assertTrue(read(self.worker.root / "status.json")["teardown_verified"])
        self.assertTrue(self.api.lock)
        self.pin.transport.owned()

    def test_lingering_rate_holds_lease(self):
        self.api.extra_ticks = 1
        with patch.object(pool, "METER_TRIES", 1), self.assertRaises(ValueError):
            self.worker.settle()
        self.assertTrue(self.api.lock)
        self.assertTrue(read(self.worker.root / "budget.json")["active"])
        self.assertNotIn(self.pin.transport.pilot.NAME, self.api.stops)

    def test_concurrent_limit_rechecked_under_lock(self):
        third = fake_runner(self.root, self.api, "a100-abliterated", 350)
        with self.assertRaises(ValueError):
            third.reserve()
        self.assertEqual(len(self.api.sessions), 2)

    def test_duplicate_roster_and_fractional_assignment_rejected(self):
        for action, bad in [("sessions", lambda line: line + "\n" + line),
                            ("usage", lambda line: line + ".5")]:
            def call(cmd, **kwargs):
                text = self.api.colab(cmd).stdout
                return SimpleNamespace(stdout=bad(text) if cmd == action else text)
            with self.assertRaises(ValueError):
                pool.meter(SimpleNamespace(colab=call))

    def test_failed_worker_before_rate_preserves_pin_and_releases_last_lock(self):
        self.worker.settle()
        self.worker.phase = "starting"
        with patch.object(self.worker.transport, "allocate", side_effect=OSError("launch failed")):
            with self.assertRaises(OSError):
                self.worker.reserve()
        self.pin.sample()
        self.worker.settle()
        self.assertEqual(self.api.sessions, {self.pin.transport.pilot.NAME: 132})
        self.assertTrue(self.api.lock)
        self.pin.sample()
        self.pin.settle()
        self.assertIsNone(self.api.lock)

    def test_failed_confirmation_stops_only_observed_worker(self):
        self.worker.settle()
        self.worker.phase = "starting"
        original = self.worker.transport.allocate

        def timeout(before_launch):
            original(before_launch)
            raise TimeoutError

        with patch.object(self.worker.transport, "allocate", timeout), self.assertRaises(TimeoutError):
            self.worker.reserve()
        self.worker.settle()
        self.pin.sample()
        self.assertEqual(self.api.sessions, {self.pin.transport.pilot.NAME: 132})
        self.pin.settle()
        self.assertIsNone(self.api.lock)

    def test_stop_requires_auth_before_lease_lookup(self):
        w = SimpleNamespace(Handler=object, Warm=object, Colab=object)
        pool.install(w, 100., 2, "test")
        handler = w.Handler()
        handler.server = SimpleNamespace(key="synthetic")
        handler.path = "/stop/stale"
        handler.headers = {}
        handler.reply = lambda code, body: code
        self.assertEqual(handler.do_POST(), 401)

    def test_timeout_with_no_observed_session_keeps_reservation(self):
        self.worker.settle()
        self.worker.phase = "starting"

        def timeout(before_launch):
            before_launch()
            raise TimeoutError
        with patch.object(self.worker.transport, "allocate", timeout), self.assertRaises(TimeoutError):
            self.worker.reserve()
        with self.assertRaises(ValueError):
            self.worker.settle()
        self.pin.sample()
        self.assertTrue(self.api.lock)
        self.assertTrue(read(self.worker.root / "budget.json")["active"])
