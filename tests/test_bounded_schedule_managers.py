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


class Bounded(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        home = Path(root.name)
        grant = home / "policy.md"
        digest = home / "approved.sha256"
        grant.write_bytes(b"fixture")
        digest.write_text(hashlib.sha256(b"fixture").hexdigest())
        self.lock = dict(owner="t4", session="t4-fixture", token="fixture")
        cw = SimpleNamespace(admission_path=lambda: home / "lock", admission_read=lambda: self.lock)
        self.status = dict(status="ready", gpu={"gpu": "Tesla T4"}, cap_cu=10,
                           model="qwen4-35b-abliterated-ud-iq2-xs", settled_cu=5, estimated_cumulative_cu=6)
        self.t4 = SimpleNamespace(
            MODEL=self.status["model"], HOST="127.0.0.1", PORT=8099, GPU="T4", RATE=1, RESERVE=120,
            PROFILE={"session_prefix": "t4-"}, PROFILE_NAME="t4-qwen4-abliterated",
            use_profile=Mock(), ROOT=home, _guard_root=Mock(), _today_utc_date=lambda: "2026-12-17",
            MARKER=home / "marker", CAP=10, bench=SimpleNamespace(cw=cw), _plain_file=Mock(return_value=True),
            _configured_cap=Mock(return_value=10), _daily_total=Mock(return_value=5),
            valid_number=lambda v: isinstance(v, (float, int)) and v >= 0,
            load_ledger=lambda _: dict(spent=5, active=dict(session="t4-fixture", lock="fixture", before=20)),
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
        self.assertNotIn("private-marker", str(calls))
        self.local.request.assert_not_called()

    def test_stopped_t4_holds_without_contacting_proxy(self):
        self.t4.load_ledger = lambda _: {"active": None}
        self.t4._plain_file.return_value = False
        bridge.t4()
        self.assertEqual(self.sent, [{"ready": False}])
        self.t4.local_request.assert_not_called()
        bridge.packet.assert_not_called()

    def test_stopped_t4_still_rejects_unverified_teardown(self):
        self.t4.load_ledger = lambda _: {"active": None}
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
