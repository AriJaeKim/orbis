"""Synthetic provider and ledgers. Never import the installed warm server or invoke its CLI."""
import contextlib
import datetime
import io
import subprocess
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
    default = 10. if profile == pool.STANDING else 25.
    pool.install(w, 100., 2, "build", default, default)
    w.Warm.module = w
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

    def test_rate_ceiling_is_aggregate_and_precedes_allocation(self):
        self.worker.settle()
        self.worker.phase = "starting"
        self.worker.module.RATE = 18.69
        with patch.object(self.worker.transport, "allocate") as allocate, self.assertRaises(ValueError):
            self.worker.reserve()
        allocate.assert_not_called()
        self.assertIsNone(self.worker.ledger["active"])
        self.worker.module.RATE = 18.68
        self.worker.reserve()
        name = self.worker.transport.pilot.NAME
        self.api.sessions[name] = 1868
        self.worker.ledger["active"].update(rate_ticks=1868, cu_per_hour=18.68)
        put(self.worker.root / "budget.json", self.worker.ledger)
        self.worker.sample()
        self.api.extra_ticks = 1
        with self.assertRaises(ValueError):
            self.worker.sample()

    def test_live_rate_rechecked_immediately_before_launch(self):
        self.worker.settle()
        self.worker.phase = "starting"
        def spike(before_launch):
            self.api.extra_ticks = 2001
            before_launch()
            self.fail("allocation authorized over ceiling")
        with patch.object(self.worker.transport, "allocate", spike), self.assertRaises(ValueError):
            self.worker.reserve()
        self.api.extra_ticks = 0
        self.worker.settle()
        self.pin.sample()

    def test_final_settlement_requires_both_zeros_and_latches(self):
        self.worker.settle()
        self.api.extra_ticks = 1
        with patch.object(pool, "METER_TRIES", 1), self.assertRaises(ValueError):
            self.pin.settle()
        self.assertFalse(self.api.sessions)
        marker = self.pin.module.MARKER
        self.assertEqual(read(marker)["status"], "unverified")
        self.api.extra_ticks = 0
        self.pin.settle()
        self.assertTrue(marker.exists())
        self.worker.phase = "starting"
        with self.assertRaises(ValueError):
            self.worker.reserve()
        self.assertFalse(self.api.sessions)

    def test_lingering_rate_holds_lease(self):
        self.api.extra_ticks = 1
        with patch.object(pool, "METER_TRIES", 1), self.assertRaises(ValueError):
            self.worker.settle()
        self.assertTrue(self.api.lock)
        self.assertTrue(read(self.worker.root / "budget.json")["active"])
        self.assertNotIn(self.pin.transport.pilot.NAME, self.api.stops)

    def test_interrupted_meter_commit_preserves_exact_ledger_debit(self):
        self.api.balance = 197.
        meter = self.root / "colab-pool" / "meter.json"

        def interrupt(path, doc):
            if path == meter and "pending" not in doc:
                raise OSError("meter write interrupted")
            put(path, doc)

        with patch.object(self.worker.module, "_save_json", interrupt), self.assertRaises(OSError):
            self.worker.settle()
        self.assertEqual(read(meter)["balance"], 200.)
        self.assertEqual(read(meter)["pending"], dict(directory=self.worker.root.name,
                         lease_id=self.worker.lease, spent=3., charge=3.))
        self.assertIsNone(read(self.worker.root / "budget.json")["active"])
        with self.assertRaises(ValueError):
            self.pin.sample()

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

    def test_unverified_teardown_refuses_new_inference(self):
        w = self.worker.module
        put(w.MARKER, {"status": "unverified"})
        handler = w.Handler()
        handler.path = "/v1/chat/completions"
        handler.reply = lambda code, body: code
        self.assertEqual(handler.do_POST(), 409)
        self.assertTrue(handler.close_connection)

    def test_stop_requires_auth_before_lease_lookup(self):
        w = SimpleNamespace(Handler=object, Warm=object, Colab=object)
        pool.install(w, 100., 2, "test", 10., 10.)
        handler = w.Handler()
        handler.server = SimpleNamespace(key="synthetic")
        handler.path = "/stop/stale"
        handler.headers = {}
        handler.reply = lambda code, body: code
        self.assertEqual(handler.do_POST(), 401)

    def test_failure_detail_is_bounded_and_redacted_on_disk_and_stderr(self):
        server = SimpleNamespace(ROOT=self.root, PROFILE_NAME="worker", _guard_root=lambda _: None)
        with patch.dict(sys.modules, qwen4_colab_warm_server=server), patch.object(
                sys, "argv", ["pool", "script", "start", "worker"]), contextlib.redirect_stderr(io.StringIO()) as err:
            pool.report_error(ValueError("bad roster token=SECRET " + "x" * 500))
        detail = (self.root / "last-error.txt").read_text()
        self.assertEqual(detail, err.getvalue().strip())
        self.assertIn("ValueError: bad roster", detail)
        self.assertNotIn("SECRET", detail)
        self.assertLessEqual(len(detail), 240)

    def test_report_error_removes_temp_file_on_write_or_replace_failure(self):
        server = SimpleNamespace(ROOT=self.root, PROFILE_NAME="worker", _guard_root=lambda _: None)
        previous = self.root / "last-error.txt"
        previous.write_text("previous", encoding="utf8")
        before = set(self.root.iterdir())
        with patch.dict(sys.modules, qwen4_colab_warm_server=server), patch.object(
                sys, "argv", ["pool", "script", "start", "worker"]), contextlib.redirect_stderr(io.StringIO()):
            with patch.object(pool.os, "replace", side_effect=OSError("replace failed")) as replace:
                pool.report_error(ValueError("bad roster"))
                replace.assert_called_once()
            self.assertEqual(set(self.root.iterdir()), before)
            # An unpaired surrogate makes the real UTF-8 temporary file write fail.
            pool.report_error(ValueError("bad roster \ud800"))
            self.assertEqual(set(self.root.iterdir()), before)
            self.assertEqual(previous.read_text(encoding="utf8"), "previous")

    def test_single_worker_override_and_reset_are_rechecked(self):
        w = self.worker.module
        config = read(w.RUST_TOGGLES_PATH)
        pacing = config["provider_pacing"]["colab"]
        del pacing["max_concurrent_runtimes"]
        pacing["per_runtime_cu_cap"] = 13.
        put(w.RUST_TOGGLES_PATH, config)
        pool.settings(w, 100., 1, 13., 25.)
        del pacing["per_runtime_cu_cap"]
        put(w.RUST_TOGGLES_PATH, config)
        with self.assertRaises(ValueError):
            pool.settings(w, 100., 1, 13., 25.)
        pool.settings(w, 100., 1, 25., 25.)

    def test_write_failures_leave_memory_equal_to_disk(self):
        self.worker.settle()
        self.worker.phase = "starting"
        w = self.worker.module
        save = w.save_ledger
        for fail_at in [1, 2]:
            writes = 0

            def fail(root, data):
                nonlocal writes
                writes += 1
                if writes == fail_at:
                    raise OSError("failed write")
                save(root, data)

            with patch.object(w, "save_ledger", fail), self.assertRaises(OSError):
                self.worker.reserve()
            self.assertEqual(self.worker.ledger, read(self.worker.root / "budget.json"))
        self.worker.settle()
        self.pin.sample()

    def test_remote_probe_requires_idle_pilot_and_returns_balance(self):
        with patch.object(pool, "warm_server", return_value=self.worker.module), patch.object(
                subprocess, "run", side_effect=AssertionError("unexpected PATH lookup")):
            with self.assertRaises(ValueError):
                pool.check_sessions()
            self.api.sessions = {"unrelated": 0}
            with self.assertRaises(ValueError):
                pool.check_sessions()
            self.api.sessions.clear()
            self.api.extra_ticks = 1
            with self.assertRaises(ValueError):
                pool.check_sessions()
            self.api.extra_ticks = 0
            self.assertEqual(pool.check_sessions(), self.api.balance)

    def test_failed_new_after_allocation_stops_and_charges_remote(self):
        self.worker.settle()
        self.pin.settle()
        self.worker.phase = "starting"
        original = self.worker.transport.allocate

        def rejected(before_launch):
            original(before_launch)
            self.api.balance -= 0.5
            return subprocess.CompletedProcess(["colab.exe", "new"], 1)

        with patch.object(self.worker.transport, "allocate", rejected), self.assertRaises(subprocess.CalledProcessError):
            self.worker.reserve()
        name = self.worker.transport.pilot.NAME
        self.assertIn(name, self.api.sessions)
        self.worker.settle()
        self.assertEqual(self.api.stops[-1], name)
        self.assertFalse(self.api.sessions)
        self.assertEqual(self.worker.ledger["daily_spent"], 0.5)
        self.assertIsNone(self.worker.ledger["active"])
        self.assertIsNone(self.api.lock)

    def test_cli_stderr_is_safe_and_bounded(self):
        for reason in [b"quota exceeded\xff token=PRIVATE", "quota exceeded " + "x" * 500]:
            with contextlib.redirect_stderr(io.StringIO()) as err:
                pool.report_error(subprocess.CalledProcessError(1, ["new", "PRIVATE"], stderr=reason))
            self.assertIn("quota exceeded", err.getvalue())
            self.assertNotIn("PRIVATE", err.getvalue())
            self.assertLessEqual(len(err.getvalue().strip()), 240)

    def test_ready_removes_previous_failure(self):
        error = self.worker.root / "last-error.txt"
        error.write_text("old failure")
        self.worker.phase = "ready"
        self.worker.publish()
        self.assertFalse(error.exists())

    def test_rejected_new_after_recheck_releases_last_lock(self):
        self.worker.settle()
        self.pin.settle()
        self.worker.phase = "starting"

        def rejected(before_launch):
            before_launch()
            raise subprocess.CalledProcessError(1, ["colab.exe", "new"])

        with patch.object(self.worker.transport, "allocate", rejected), self.assertRaises(subprocess.CalledProcessError):
            self.worker.reserve()
        self.worker.settle()
        self.assertIsNone(read(self.worker.root / "budget.json")["active"])
        self.assertEqual(read(self.worker.root / "status.json")["status"], "stopped")
        self.assertIsNone(self.api.lock)

    def test_reservations_respect_each_runtime_ceiling(self):
        self.assertEqual(self.pin.ledger["active"]["committed_cu"], 10.)
        self.assertEqual(self.worker.ledger["active"]["committed_cu"], 25.)

    def test_timeout_with_no_observed_session_keeps_reservation(self):
        self.worker.settle()
        self.worker.phase = "starting"

        def timeout(before_launch):
            before_launch()
            raise subprocess.TimeoutExpired("colab.exe new", 30)
        with patch.object(self.worker.transport, "allocate", timeout), self.assertRaises(subprocess.TimeoutExpired):
            self.worker.reserve()
        with self.assertRaises(ValueError):
            self.worker.settle()
        self.pin.sample()
        self.assertTrue(self.api.lock)
        self.assertTrue(read(self.worker.root / "budget.json")["active"])
