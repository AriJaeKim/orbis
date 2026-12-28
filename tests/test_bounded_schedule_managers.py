"""Exercise the embedded schedule adapter with synthetic managers and no sockets."""
import hashlib
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

SOURCE = Path(__file__).resolve().parents[1] / "rust/crates/fw-daemon/src/bounded_text/managed.py"
SPEC = importlib.util.spec_from_file_location("bounded_test", SOURCE)
bridge = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(bridge)


def packet(model):
    return {"model": model, "max_tokens": 256, "stream": False,
            "messages": [{"role": "user", "content": "private-marker"}]}


class WindowsProcessFilter(unittest.TestCase):
    @unittest.skipUnless(sys.platform == "win32", "Windows CIM adapter")
    def test_classify_local_work_without_counting_light_delegates(self):
        fixture = """
        function Get-CimInstance {
            [pscustomobject]@{Name='node.exe'; CommandLine='node codex.js build and test'; ProcessId=1; ParentProcessId=0}
            [pscustomobject]@{Name='cargo.exe'; CommandLine='cargo test'; ProcessId=2; ParentProcessId=1}
            [pscustomobject]@{Name='rustc.exe'; CommandLine='rustc'; ProcessId=3; ParentProcessId=2}
            [pscustomobject]@{Name='python.exe'; CommandLine='python tools/verify.py'; ProcessId=4; ParentProcessId=0}
            [pscustomobject]@{Name='claude.exe'; CommandLine='claude'; ProcessId=5; ParentProcessId=0}
        }
        """
        run = bridge.subprocess.check_output

        def synthetic(args, **kwargs):
            # A cold hosted runner can spend the probe deadline starting PowerShell.
            # Check the live deadline separately from this fixture's classification.
            self.assertEqual(kwargs["timeout"], 10)
            self.assertEqual(kwargs["creationflags"], bridge.subprocess.CREATE_NO_WINDOW)
            return run([*args[:-1], fixture + args[-1]], **{**kwargs, "timeout": 30})

        with patch.object(bridge.subprocess, "check_output", side_effect=synthetic):
            self.assertEqual(bridge.active_heavy_jobs(), 2)


    @unittest.skipUnless(sys.platform == "win32", "Windows CIM adapter")
    def test_process_timeout_cannot_report_an_idle_host(self):
        timeout = bridge.subprocess.TimeoutExpired("powershell.exe", 10)
        with patch.object(bridge.subprocess, "check_output", side_effect=timeout) as run:
            with self.assertRaises(bridge.subprocess.TimeoutExpired):
                bridge.active_heavy_jobs()
        self.assertEqual(run.call_args.kwargs["timeout"], 10)
        run.assert_called_once()


class PooledDailyTotal(unittest.TestCase):
    def test_ready_pin_counts_today_across_tiers_without_rewriting_receipt(self):
        today = "2026-12-17"
        active = dict(lease_id="a" * 32, pinned=True)
        ledger = dict(spent=8, daily_spent=2, daily_date=today, active=active)
        idle = dict(spent=10, daily_spent=3, daily_date=today, active=None)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "status.json"
            ready = dict(status="ready", lease_id=active["lease_id"])
            path.write_text(json.dumps(ready))
            receipt = json.loads(path.read_text())
            others = [idle, dict(idle, daily_date="2026-12-16")]
            self.assertEqual(bridge._daily_total(today, ledger, receipt, others), 5)
            self.assertEqual(receipt, ready)
            for bad in [dict(receipt, status="unverified"), dict(receipt, lease_id="b" * 32)]:
                with self.assertRaises(RuntimeError):
                    bridge._daily_total(today, ledger, bad, others)


class Bounded(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        home = Path(root.name)
        grant = home / "policy.md"
        digest = home / "approved.sha256"
        grant.write_bytes(b"fixture")
        digest.write_text(hashlib.sha256(b"fixture").hexdigest())
        self.lock = dict(owner="qwen4-ablit-t4", session="qwen4-ablit-t4-" + "a" * 32, token="fixture")
        self.ledger = dict(spent=5, daily_date="2026-12-17", daily_spent=5,
                           active=dict(session=self.lock["session"], lock="fixture", before=2900))
        cw = SimpleNamespace(admission_path=lambda: home / "lock", admission_read=lambda: self.lock)
        self.status = dict(status="ready", gpu={"gpu": "Tesla T4"}, cap_cu=10,
                           model="qwen4-35b-abliterated-ud-iq2-xs", settled_cu=5, estimated_cumulative_cu=6)
        self.t4 = SimpleNamespace(
            MODEL=self.status["model"], HOST="127.0.0.1", PORT=8099, GPU="T4", RATE=1, RESERVE=120,
            PROFILE={"session_prefix": "qwen4-ablit-t4-"}, PROFILE_NAME="t4-qwen4-abliterated",
            use_profile=Mock(), ROOT=home, _guard_root=Mock(), _today_utc_date=lambda: "2026-12-17",
            MARKER=home / "marker", CAP=10, bench=SimpleNamespace(cw=cw), _plain_file=Mock(return_value=True),
            _configured_cap=Mock(return_value=10), _daily_total=Mock(return_value=5),
            valid_number=lambda v: isinstance(v, (float, int)) and v >= 0,
            load_ledger=lambda _: self.ledger,
            local_request=Mock(side_effect=[self.status, {"completion": True}]), GuardError=ValueError)
        self.swap = SimpleNamespace(NO_WINDOW=0, gpu_sample=lambda: ("fixture", 9000),
                                    processes=Mock(return_value=[{"ProcessId": 1}]),
                                    colibri_activity=Mock(return_value=(0, 0)))
        self.local = SimpleNamespace(
            MODEL="qwen4-35b-a3b-colibri", HOST="127.0.0.1", PORT=8096, BACKEND="colibri", swap=self.swap,
            status=Mock(), start=Mock(), check_ready=lambda: True, check_ram=lambda: (40, 50),
            request=Mock(return_value=(200, {})))
        self.alive = dict(alive=True, healthy=True, model=self.local.MODEL, port=8096, pid=1)
        self.local.status.return_value = self.alive
        self.sent = []
        for guard in [
            patch.dict(bridge.os.environ, ORBIS_GRANT_PATH=str(grant), ORBIS_GRANT_DIGEST_PATH=str(digest)),
            patch.dict(sys.modules, qwen4_local_warm_server=self.local, qwen4_colab_warm_server=self.t4),
            patch.object(bridge, "active_heavy_jobs", return_value=0),
            patch.object(bridge, "emit", side_effect=self.sent.append),
            patch.object(bridge, "packet", side_effect=packet),
            patch.object(bridge.threading, "Thread"),
            patch("socket.socket", side_effect=AssertionError("unexpected connection")),
        ]:
            guard.start()
            self.addCleanup(guard.stop)

    def test_t4_requires_verified_operator_policy(self):
        for path in ("", "relative", bridge.os.environ["ORBIS_GRANT_PATH"]):
            with patch.dict(bridge.os.environ, ORBIS_GRANT_DIGEST_PATH=path):
                with self.assertRaises(RuntimeError):
                    bridge.t4()
        self.t4.use_profile.assert_not_called()

    def test_t4_one_authenticated_manager_request_after_status(self):
        # Only a public fixture is passed to this endpoint.
        bridge.packet.side_effect = lambda m: dict(packet(m), messages=[{"content": "synthetic"}])
        bridge.t4()
        self.t4.use_profile.assert_called_once_with("t4-qwen4-abliterated")
        calls = self.t4.local_request.call_args_list
        self.assertEqual([c.args[1:3] for c in calls], [(8099, "/status"), (8099, "/v1/chat/completions")])
        self.assertGreater(self.sent[0]["committed_cu"], 1)
        self.assertEqual(self.sent[0]["period_id"], "2026-12")
        self.assertEqual(self.sent[0]["balance_before_cu"], 2900)
        self.assertNotIn("lock", self.sent[0])
        self.assertNotIn("private-marker", str(calls))
        self.local.request.assert_not_called()

    def use_pool(self):
        self.lock.update(owner="orbis-pool", session=None)
        active = self.ledger["active"]
        del active["before"]
        active.update(lease_id="a" * 32, pinned=True, job="", committed_cu=5, rate_ticks=100, cu_per_hour=1)
        self.t4.RUST_TOGGLES_PATH = self.t4.ROOT / "toggles.json"
        self.t4.PROFILES = {self.t4.PROFILE_NAME: {"root": self.t4.ROOT}}
        self.files = {
            "toggles.json": {"provider_pacing": {"colab": {}}},
            "meter.json": {"lock": "fixture", "balance": 2900},
            "status.json": {"status": "ready", "lease_id": active["lease_id"]},
            "last-result.json": None,
        }
        self.t4._strict_object = lambda path: self.files[path.name]

    def test_t4_accepts_pinned_single_runtime_pool(self):
        self.use_pool()
        bridge.t4()
        self.assertEqual(self.sent[0]["balance_before_cu"], 2900)
        self.assertTrue(self.sent[0]["lease_verified"])
        self.t4._daily_total.assert_not_called()
        self.assertEqual(self.sent[1], {"completion": True})

    def test_t4_pool_rejects_unverified_or_shared_lease(self):
        self.use_pool()
        for obj, change in [(self.lock, {"owner": "other"}),
                            (self.files["meter.json"], {"lock": "old"}),
                            (self.files["meter.json"], {"pending": {}}),
                            (self.files["status.json"], {"lease_id": "old"}),
                            (self.files["toggles.json"]["provider_pacing"]["colab"], {"max_concurrent_runtimes": 2}),
                            (self.ledger["active"], {"pinned": False})]:
            with patch.dict(obj, change), self.assertRaises(RuntimeError):
                bridge.t4()
        self.t4.local_request.assert_not_called()
        self.ledger["active"]["committed_cu"] = 1
        bridge.t4()
        self.assertEqual(self.sent, [{"ready": False}])

    def test_manager_daily_schema_rejects_missing_or_corrupt_budget(self):
        for key in ("daily_date", "daily_spent", "spent"):
            with patch.dict(self.ledger):
                del self.ledger[key]
                with self.assertRaises(RuntimeError):
                    bridge.t4()
        self.ledger["daily_spent"] = -1
        with self.assertRaises(RuntimeError):
            bridge.t4()
        self.t4.local_request.assert_not_called()

    def test_heavy_job_roots_exclude_light_delegates_and_include_external_jobs(self):
        rows = [dict(pid=1, parent=0, heavy=False), dict(pid=2, parent=1, heavy=False),
                dict(pid=3, parent=2, heavy=True), dict(pid=4, parent=3, heavy=False),
                dict(pid=5, parent=4, heavy=True)]
        self.assertEqual(bridge.heavy_job_count(rows), 1)
        rows.append(dict(pid=6, parent=0, heavy=True))
        bridge.active_heavy_jobs.return_value = bridge.heavy_job_count(rows)
        bridge.local()
        self.assertEqual(self.sent, [{"busy": True}])
        self.local.status.assert_not_called()
        with self.assertRaises(RuntimeError):
            bridge.heavy_job_count([])

    def test_local_rechecks_heavy_jobs_before_forwarding(self):
        bridge.active_heavy_jobs.side_effect = [0, 1, 2]
        bridge.local()
        self.assertEqual(self.sent[0]["heavy_jobs"], 1)
        self.assertEqual(self.sent[1:], [{"busy": True}])
        self.assertEqual([c.args[0] for c in self.local.request.call_args_list], ["/health"] * 2)

    def test_stopped_t4_holds_without_contacting_proxy(self):
        self.ledger["active"] = None
        self.t4._plain_file.return_value = False
        bridge.t4()
        self.assertEqual(self.sent, [{"ready": False}])
        self.t4.local_request.assert_not_called()
        bridge.packet.assert_not_called()

    def test_stopped_t4_still_rejects_unverified_teardown(self):
        self.ledger["active"] = None
        self.t4.MARKER.touch()
        with self.assertRaises(RuntimeError):
            bridge.t4()
        self.t4.MARKER.unlink()
        self.lock["unverified"] = True
        with self.assertRaises(RuntimeError):
            bridge.t4()
        self.assertEqual(self.sent, [])
        self.t4.local_request.assert_not_called()

    def test_t4_status_refused_holds_before_packet(self):
        self.t4.local_request.side_effect = ConnectionRefusedError()
        bridge.t4()
        self.assertEqual(self.sent, [{"ready": False}])
        self.t4.local_request.assert_called_once_with(self.t4.ROOT, 8099, "/status")
        bridge.packet.assert_not_called()

    def test_t4_budget_holds_before_packet(self):
        self.t4._daily_total.return_value = 9
        bridge.t4()
        self.assertEqual(self.sent, [{"ready": False}])
        bridge.packet.assert_not_called()
        self.assertEqual(self.t4.local_request.call_count, 1)

    def test_t4_lock_change_during_admission_stops_forward(self):
        def changed(model):
            self.lock["token"] = "different"
            return packet(model)
        bridge.packet.side_effect = changed
        with self.assertRaises(RuntimeError):
            bridge.t4()
        self.assertEqual(self.t4.local_request.call_count, 1)

    def test_t4_unverified_lock_or_wrong_device_is_refused(self):
        self.lock["status"] = "unverified"
        with self.assertRaises(RuntimeError):
            bridge.t4()
        self.t4.local_request.assert_not_called()
        self.lock.pop("status")
        self.status["gpu"]["gpu"] = "L4"
        with self.assertRaises(RuntimeError):
            bridge.t4()
        bridge.packet.assert_not_called()

    def test_local_cold_start_and_one_device_only_request(self):
        self.local.status.side_effect = [{"alive": False}, self.alive]
        self.swap.processes.side_effect = [[], [{"ProcessId": 1}], [{"ProcessId": 1}]]
        bridge.local()
        self.local.start.assert_called_once_with()
        self.assertEqual(self.sent[0]["url"], "http://127.0.0.1:8096")
        self.assertNotIn("private-marker", str(self.sent))
        posts = [c for c in self.local.request.call_args_list if c.args[0] == "/v1/chat/completions"]
        self.assertEqual(len(posts), 1)
        self.assertIn("private-marker", str(posts))
        self.t4.local_request.assert_not_called()

    def test_local_never_evicts_an_owner_or_starts_without_vram(self):
        self.local.status.return_value = {"alive": False}
        bridge.local()
        self.assertEqual(self.sent, [{"busy": True}])
        self.swap.processes.return_value = []
        self.swap.gpu_sample = lambda: ("fixture", 8999)
        bridge.local()
        self.assertEqual(self.sent, [{"busy": True}] * 2)
        self.local.start.assert_not_called()
        bridge.packet.assert_not_called()
        self.t4.local_request.assert_not_called()

    def test_local_gpu_claimed_under_transition_lock_is_busy(self):
        self.local.status.return_value = {"alive": False}
        self.swap.processes.return_value = []
        self.local.start.side_effect = lambda: self.swap.release_bonsai([{"ProcessId": 2}])
        bridge.local()
        self.assertEqual(self.sent, [{"busy": True}])
        bridge.packet.assert_not_called()

    def test_local_busy_does_not_read_input(self):
        self.swap.colibri_activity.return_value = (1, 2)
        bridge.local()
        self.assertEqual(self.sent, [{"busy": True}])
        bridge.packet.assert_not_called()
        self.t4.local_request.assert_not_called()

    def test_local_error_has_no_replay_or_cloud_call(self):
        self.local.request.side_effect = [(200, {}), (200, {}), ConnectionRefusedError()]
        with self.assertRaises(ConnectionRefusedError):
            bridge.local()
        self.assertEqual(self.local.request.call_count, 3)
        self.t4.local_request.assert_not_called()

    def test_local_holds_on_resource_pressure(self):
        self.local.check_ram = Mock(side_effect=[
            (85, 50), (50, 85), RuntimeError("RAM guard: physical 50% and commit 90%"),
        ])
        for _ in range(3):
            bridge.local()
        self.assertEqual(self.sent, [{"ready": False}] * 3)
        bridge.packet.assert_not_called()
        self.local.request.assert_not_called()
        self.t4.local_request.assert_not_called()

    def test_local_unknown_ram_still_fails(self):
        self.local.check_ram = Mock(side_effect=RuntimeError("Invalid Windows RAM telemetry"))
        with self.assertRaises(RuntimeError):
            bridge.local()
        self.assertEqual(self.sent, [])

    def test_local_commit_pressure_after_packet_holds_before_forwarding(self):
        self.local.check_ram = Mock(side_effect=[(50, 50), (50, 85)])
        bridge.local()
        self.assertTrue(self.sent[0]["ready"])
        self.assertEqual(self.sent[1:], [{"ready": False}])
        self.assertEqual([c.args[0] for c in self.local.request.call_args_list], ["/health"] * 2)
