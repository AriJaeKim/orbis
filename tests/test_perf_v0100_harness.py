"""Synthetic fixtures only. Never connect to a real daemon or phone."""
import contextlib
import hashlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch, Mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
try:
    from tools.perf_v0100 import daemon_gates as gates, fixture, web_boot
    from tools.perf_v0100 import cli, control_apk as apk, daemon_probe as daemon, paired_stats as stats
finally:
    sys.path.pop(0)


class PairedTests(unittest.TestCase):
    def test_schedule(self):
        self.assertEqual(stats.schedule(5), ["BC", "CB", "BC", "CB", "BC"])
        self.assertEqual(stats.schedule(50).count("BC"), 25)

    def test_nearest_rank(self):
        self.assertEqual(stats.percentiles(list(range(50, 0, -1))),
                         {"p50": 25, "p95": 48, "p99": 50})
        for values in ([], [False], [float("nan")]):
            with self.assertRaises(ValueError):
                stats.percentiles(values)

    def test_paired_bootstrap(self):
        self.assertEqual(stats.paired_ci95([2, 200, 20], [1, 199, 19]), [-1, -1])
        self.assertEqual(stats.paired_ci95([1, 3], [2, 6]), [1, 3])
        with self.assertRaises(ValueError):
            stats.paired_ci95([1, 2], [1])

    def test_matrix(self):
        good = {"status": "PASS", "throttled": False}
        self.assertEqual(stats.evaluate_matrix(["a"], {"a": good})["status"], "FAIL")
        for bad in (None, {}, {"status": "PASS"}, dict(good, status="UNTESTED"), {"status": "unknown"},
                    {"status": "FAIL"}, dict(good, throttled=True), dict(good, throttled=None)):
            self.assertEqual(stats.evaluate_matrix(["a"], {"a": bad})["status"], "FAIL")
        self.assertEqual(stats.evaluate_matrix(["a", "b"], {"a": good})["status"], "FAIL")
        self.assertEqual(stats.evaluate_matrix([], {})["status"], "FAIL")

    def test_stats_receipt(self):
        raw = b'{"baseline":[2,4],"candidate":[1,3]}'
        with tempfile.TemporaryDirectory() as folder, contextlib.redirect_stdout(io.StringIO()) as out:
            path = Path(folder) / "pairs.json"
            path.write_bytes(raw)
            self.assertEqual(cli.main(["stats", str(path)]), 1)
        receipt = json.loads(out.getvalue())
        self.assertEqual(receipt["result"]["input_sha256"], hashlib.sha256(raw).hexdigest())
        self.assertEqual(receipt["sha256"], stats.digest(receipt["result"]))


MEMINFO = """
                   Pss  Private  Private  SwapPss      Rss     Heap     Heap     Heap
                 Total    Dirty    Clean    Dirty    Total     Size    Alloc     Free
            TOTAL  12345    6543      111       22    40000    20000    10000    10000
        TOTAL PSS: 12345             TOTAL RSS: 40000       TOTAL SWAP PSS: 22
"""


class ControlTests(unittest.TestCase):
    def test_meminfo(self):
        for data in (MEMINFO, MEMINFO.split("TOTAL PSS:")[0]):
            self.assertEqual(apk.parse_meminfo(data),
                             {"rss_kib": 40000, "pss_kib": 12345, "private_dirty_kib": 6543})

    def test_no_guessing(self):
        for data in ("TOTAL 12345 6543 111 22 20000 10000 10000", MEMINFO * 2, "No process found"):
            with self.assertRaises(ValueError):
                apk.parse_meminfo(data)

    def test_metric(self):
        self.assertEqual(apk.d3_metric(29296), "RSS")
        self.assertEqual(apk.d3_metric(29297), "PSS")

    @patch.object(apk, "tool", return_value="adb")
    @patch.object(apk.sdk_tools, "run", return_value=MEMINFO)
    def test_device_receipt(self, run, _tool):
        result = apk.measure("phone1", ".")
        self.assertEqual(result["serial"], "phone1")
        self.assertEqual(result["metric"], "PSS")
        self.assertEqual(run.call_args.args[0], ["adb", "-s", "phone1", "shell",
                                                 "dumpsys", "meminfo", apk.PACKAGE])


class DaemonTests(unittest.TestCase):
    @patch.object(daemon, "HTTPConnection")
    def test_conditional_get(self, connection):
        conn = connection.return_value
        responses = [Mock(status=s) for s in (200, 200, 200, 304, 200)]
        responses[2].getheader.return_value = '"fixture"'
        conn.getresponse.side_effect = responses
        result = daemon.sample_routes(39280, 1)
        self.assertEqual(len(result), 5)
        self.assertEqual(conn.request.call_args_list[3].kwargs["headers"],
                         {"If-None-Match": '"fixture"'})
        self.assertTrue(all(call.args[0] == "GET" for call in conn.request.call_args_list))

    @patch.object(daemon, "HTTPConnection")
    def test_miss_is_not_a_304(self, connection):
        connection.return_value.getresponse.return_value.status = 200
        with self.assertRaisesRegex(ValueError, "expected 304"):
            daemon.sample_routes(39280, 1)

    @patch.object(daemon, "sample_routes", return_value={"fixture": [1, 2]})
    @patch.object(daemon, "snapshot")
    def test_process_window(self, snapshot, _routes):
        start = dict(pid=10, binary=__file__, started=1, ticks=0, hz=100, cpu_s=1, rss_bytes=10)
        snapshot.side_effect = [start, dict(start, ticks=200, cpu_s=1.5, rss_bytes=15)]
        def routes(port, count, token, warmup, keep_alive, start_probe):
            start_probe()
            return {"fixture": [1, 2]}
        _routes.side_effect = routes
        with patch.object(daemon, "listener_pid", return_value=10), patch.object(daemon, "validate"):
            result = daemon.probe(39280, "dev", 2)
        self.assertEqual(result["cpu_percent_one_core"], 25)
        self.assertEqual(result["rss_bytes"], [10, 15])
        self.assertEqual(result["binary_sha256"], hashlib.sha256(Path(__file__).read_bytes()).hexdigest())


def invoke(*argv, code=0):
    with contextlib.redirect_stdout(io.StringIO()) as out:
        actual = cli.main(list(argv))
    receipt = json.loads(out.getvalue())
    if actual != code or receipt["sha256"] != stats.digest(receipt["result"]):
        raise AssertionError(receipt)
    return receipt["result"]


class FixtureTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name).resolve()
        self.target = self.root / "orbis-perf-test"
        self.enterContext(patch.object(fixture.tempfile, "gettempdir", return_value=str(self.root)))

    def test_new_dir_only_and_verified_bytes(self):
        result = invoke("load-fixture", "--target", str(self.target))
        state = Path(result["state_dir"])
        self.assertEqual(state, fixture.verify(state))
        self.assertEqual(daemon.resolve(39450, "iso", state), (39450, "iso", state))
        for dest, raw in fixture.payload().items():
            self.assertEqual((self.target / dest).read_bytes(), raw)
        with self.assertRaises(FileExistsError):
            fixture.install(self.target)
        (self.target / "config.json").write_bytes(b"{}")
        with self.assertRaises(ValueError):
            fixture.verify(state)

    def test_reject_prod_nonfixture_and_tamper(self):
        for target in (fixture.SHARED, self.root / "daemon", self.root / "prod" / self.target.name):
            with self.assertRaises(ValueError):
                fixture.install(target)
        with patch.object(fixture, "SHARED", self.target):
            with self.assertRaises(ValueError):
                fixture.install(self.target)
        with patch.object(fixture, "regular", return_value=b"{}"):
            with self.assertRaisesRegex(ValueError, "hash"):
                fixture.install(self.target)
        self.assertFalse(self.target.exists())

    def test_no_follow(self):
        self.target.mkdir()
        link = self.root / "orbis-perf-link"
        try:
            link.symlink_to(self.target, target_is_directory=True)
        except OSError:
            # Windows may disallow symlinks. Exercise the same resolved-path
            # rejection without requesting developer mode or elevated rights.
            original = Path.resolve
            with patch.object(Path, "resolve", lambda path: self.target if path == link else original(path)):
                with self.assertRaises(ValueError):
                    fixture.check_root(link)
            return
        with self.assertRaises(ValueError):
            fixture.install(link)
        self.assertEqual(list(self.target.iterdir()), [])

    def test_default_is_fresh_and_pid_bound(self):
        result = fixture.install()
        state = Path(result["state_dir"])
        (state / "status.json").write_bytes(b'{"pid":12}')
        (state / "local-api.json").write_bytes(b'{"http_port":39550}')
        with patch.object(daemon, "HTTPConnection") as http:
            for port, pid in ((39550, 13), (39551, 12)):
                with self.assertRaises(ValueError):
                    daemon.validate(port, "iso", state, pid)
            http.assert_not_called()


class GateTests(unittest.TestCase):
    def test_ports_and_mutation_guard(self):
        self.assertEqual(daemon.resolve(None, "prod"), (39180, "prod", fixture.SHARED))
        self.assertEqual(daemon.resolve(None, "dev"), (39280, "dev", fixture.SHARED))
        for role, port in (("dev", 39180), ("prod", 39280), ("iso", None), ("invalid", 2)):
            with self.assertRaises(ValueError):
                daemon.resolve(port, role)
        with patch.object(daemon, "snapshot") as snapshot:
            for port in ("39180", "39280", "8444", "8447", "0"):
                invoke("shutdown-latency", "--port", port, "--exe", "unused", code=1)
                invoke("estop-saturate", "--port", port, code=1)
            snapshot.assert_not_called()

    @patch.object(daemon, "HTTPConnection")
    def test_environment_and_descriptor(self, http):
        response = http.return_value.getresponse.return_value
        response.status = 200
        with tempfile.TemporaryDirectory() as tmp:
            for role, port, env, name in (("prod", 39180, "production", "local-api.json"),
                                          ("dev", 39280, "staging", "local-api.staging.json")):
                (Path(tmp) / name).write_bytes(json.dumps({"http_port": port}).encode())
                response.read.return_value = json.dumps({"ok": True, "environment": env})
                daemon.validate(port, role, Path(tmp), 1)
                self.assertEqual(http.call_args.args, ("127.0.0.1", port))
                for body in (b'{}', b'{"ok":true,"environment":"wrong"}'):
                    response.read.return_value = body
                    with self.assertRaises(ValueError):
                        daemon.validate(port, role, Path(tmp), 1)

    @patch.object(daemon, "HTTPConnection")
    def test_keep_alive_and_warmup(self, http):
        responses = [Mock(status=s) for s in (200, 200, 200, 304, 200) * 3]
        http.return_value.getresponse.side_effect = responses
        routes = daemon.sample_routes(39551, 2, warmup=1, keep_alive=True)
        self.assertEqual([len(x) for x in routes.values()], [2] * 5)
        self.assertEqual(http.return_value.request.call_count, 15)
        self.assertEqual(http.return_value.request.call_args.kwargs["headers"]["Connection"], "keep-alive")
        http.return_value.close.assert_called_once()

    @patch.object(gates.time, "sleep")
    @patch.object(daemon, "snapshot")
    def test_sample_counters_and_growth(self, snapshot, sleep):
        first = dict(pid=3, started=4, binary="synthetic", hz=1, handles=5, private_bytes=90)
        snapshot.side_effect = [dict(first, cpu_s=i, ticks=i*3600, rss_bytes=(50+i)*2**20)
                                for i in range(25)]
        data = invoke("sample-daemon", "--pid", "3", "--interval-s", "3600", "--duration-s", "86400")
        self.assertEqual(data["rss_mib_per_hour_after_2h"], 1)
        self.assertAlmostEqual(data["rss_growth_percent_after_2h"], 2200/52)
        self.assertAlmostEqual(data["cpu_percent_one_core"], 100/3600)
        self.assertEqual(data["samples"][1]["handles"], 5)
        self.assertEqual(data["samples"][1]["private_bytes"], 90)
        self.assertEqual(data["soak_status"], "UNTESTED")
        self.assertEqual(sleep.call_count, 24)

    @patch.object(gates, "primary", return_value=(None, {"pid": 4}, {}))
    @patch.object(daemon, "listener_pid", return_value=4)
    @patch.object(gates, "HTTPConnection")
    @patch.object(gates, "request")
    def test_estop_full_and_partial(self, request, http, pid, primary):
        reason = None

        def respond(port, headers, method, path, body=None):
            nonlocal reason
            if path == "/v1/status":
                return 503, {"error": {"code": "too_many_connections"}}, 0, 0
            if method == "POST":
                reason = json.loads(body)["reason"]
            return 200, {"active": True, "reason": reason, "corrupt": False}, 15, 100

        request.side_effect = respond
        with patch.object(gates, "ORDINARY_SLOTS", 2):
            receipt = invoke("estop-saturate", "--port", "41000", "--count", "100")
            self.assertEqual(receipt["delivered"], 100)
            self.assertEqual(http.return_value.close.call_count, 200)
            self.assertEqual(receipt["admission_upper_ms"]["p99"], 15)
            invoke("estop-saturate", "--port", "41000", "--count", "1", code=1)
            request.side_effect = None
            request.return_value = 200, {}, 0, 0
            failure = invoke("estop-saturate", "--port", "41000", code=1)
            self.assertEqual(failure["delivered"], 0)

            self.assertEqual(failure["fill_retries"], gates.MAX_FILL_RETRIES)

    @patch.object(gates, "ORDINARY_SLOTS", 1)
    @patch.object(gates, "HTTPConnection")
    @patch.object(gates, "request")
    def test_fill_retry_never_repeats_post(self, request, http):
        busy = 503, {"error": {"code": "too_many_connections"}}, 0, 0
        for response in (OSError("lost acknowledgement"), (200, {"active": True, "reason": "x"}, 1, 2)):
            request.reset_mock()
            request.side_effect = [(200, {}, 0, 0), busy, response, busy]
            sample = {}
            if isinstance(response, Exception):
                with self.assertRaises(OSError):
                    gates.saturate(41000, {}, "x", sample)
            else:
                self.assertEqual(gates.saturate(41000, {}, "x", sample), (1, 2))
            self.assertEqual(sample["fill_retries"], 1)
            after = [] if isinstance(response, Exception) else ["GET"]
            self.assertEqual([c.args[2] for c in request.call_args_list],
                             ["GET", "GET", "POST", *after])
        self.assertEqual(http.return_value.close.call_count, 4)

    @patch.object(gates, "ORDINARY_SLOTS", 1)
    @patch.object(gates, "HTTPConnection")
    @patch.object(gates, "request")
    def test_lost_saturation_fails_without_second_post(self, request, http):
        busy = 503, {"error": {"code": "too_many_connections"}}, 0, 0
        request.side_effect = [busy, (200, {"active": True, "reason": "x"}, 1, 2), (200, {}, 0, 0)]
        sample = {}
        with self.assertRaisesRegex(ValueError, "not proven after delivery"):
            gates.saturate(41000, {}, "x", sample)
        self.assertEqual([c.args[2] for c in request.call_args_list], ["GET", "POST", "GET"])
        self.assertEqual((sample["before_probe_status"], sample["after_probe_status"]), (503, 200))

    @patch.object(gates, "HTTPConnection")
    def test_slot_connects_without_timeout_and_resets_on_close(self, http):
        conn = gates.hold_slot(41000)
        http.assert_called_once_with("127.0.0.1", 41000, timeout=None)
        names = [c[0] for c in conn.mock_calls]
        self.assertLess(names.index("connect"), names.index("sock.settimeout"))
        conn.sock.setsockopt.assert_called_once_with(
            gates.socket.SOL_SOCKET, gates.socket.SO_LINGER, gates.RESET_ON_CLOSE)

    @patch.object(gates.time, "sleep")
    @patch.object(gates, "request")
    def test_readback_waits_for_released_slots(self, request, sleep):
        busy = 503, {"error": {"code": "too_many_connections"}}, 0, 0
        request.side_effect = [busy, (200, {"active": True}, 0, 0)]
        self.assertEqual(gates.readback(41000, {}), (200, {"active": True}))
        self.assertEqual(request.call_count, 2)

    @patch.object(gates, "stop_and_wait")
    @patch.object(gates, "primary", return_value=(Path("."), {"pid": 23, "binary": __file__}, {}))
    def test_shutdown(self, primary, stop):
        for seconds, code in ((2, 0), (2.001, 1)):
            stop.return_value = seconds
            result = invoke("shutdown-latency", "--exe", __file__, "--port", "41100", code=code)
            self.assertEqual(result["shutdown_s"], seconds)
        invoke("shutdown-latency", "--exe", sys.executable, "--port", "41100", code=1)
        self.assertEqual(stop.call_count, 2)


class AndroidTests(unittest.TestCase):
    @patch.object(apk.time, "sleep")
    @patch.object(apk, "device")
    def test_api26_candidate(self, device, sleep):
        package = "org.example.test"

        def shell(*args):
            return {"pidof": "42", "dumpsys meminfo": " TOTAL 12345 6543 88 11 90000",
                    "cat": "VmRSS:\t21765 kB\n", "ps": "NAME\n" + package,
                    "dumpsys alarm": "Alarm Stats:\n  u0a15/" + package + " +1s running, 3 wakeups: 9 alarms",
                    "dumpsys batterystats": "  Apk " + package + ":\n    Wakeup alarm *walarm*:sync: 3 times"}[
                        " ".join(args[:2]) if args[0] == "dumpsys" else args[0]]

        device.return_value.side_effect = shell
        receipt = invoke("measure-apk", "--serial", "synthetic", "--package", package,
                         "--idle-s", "3600")
        self.assertEqual(receipt["rss_source"], "/proc/42/status:VmRSS")
        self.assertEqual(receipt["rss_kib"], 21765)
        self.assertEqual(receipt["webview_ram_bytes"], 0)
        self.assertEqual(receipt["wakeups"], {"alarm": 3, "batterystats": 3})
        self.assertEqual(receipt["wakeups_per_min"], 0)
        device.return_value.assert_any_call("cat", "/proc/42/status")
        self.assertEqual(sleep.call_count, 3600 // apk.IDLE_POLL_S)

    def test_same_indent_alarm_stats(self):
        for indent in ("  ", ""):
            with self.subTest(indent=indent):
                header = f"{indent}Alarm Stats:\n"
                other = f"{indent}u0a22:org.other +1s running, 7 wakeups: 8 alarms\n"
                app = "u0a15/org.app +10ms running, 4 wakeups: 6 alarms\n"
                for prefix in ("", "*ACTIVE* "):
                    dump = header + other + indent + "    Nested detail:\n" + indent + prefix + app
                    self.assertEqual(apk.alarm_count(dump, "org.app"), 4)
                self.assertEqual(apk.alarm_count(header + other, "org.app"), 0)
                for tail in ("", "unknown format\n", header + other, f"{indent}Next section:\n" + other):
                    self.assertIsNone(apk.alarm_count(header + tail, "org.app"))

    def test_multiline_alarm_stats(self):
        for indent in ("", "  "):
            header = f"{indent}Alarm Stats:\n"
            other = f"{indent}u0a22:org.other +1s running, 7 wakeups: 8 alarms\n"
            for prefix in ("", "*ACTIVE* "):
                with self.subTest(indent=indent, prefix=prefix):
                    target = f"{indent}{prefix}u0a15:org.app:\n"
                    app = target + f"{indent}  +1s running, 4 wakeups: 6 alarms\n"
                    zero = target + f"{indent}  0 running, 4 wakeups: 6 alarms\n"
                    self.assertEqual(apk.alarm_count(header + other + zero, "org.app"), 4)
                    inline = f"{indent}{prefix}u0a15/org.app"
                    for suffix in ("", " +1s running, bad wakeups:", " bad running, 0 wakeups:"):
                        with self.subTest(suffix=suffix):
                            self.assertIsNone(apk.alarm_count(header + other + inline + suffix, "org.app"))
                    for total in (
                        "", f"{indent}  +1s running, bad wakeups:", f"{indent}0 running, 4 wakeups:",
                        f"{indent}  bad running, 0 wakeups:",
                    ):
                        with self.subTest(total=total):
                            self.assertIsNone(apk.alarm_count(header + other + target + total, "org.app"))
                    self.assertEqual(apk.alarm_count(header + app, "org.app"), 4)
                    self.assertEqual(apk.alarm_count(header + other + app, "org.app"), 4)
                    self.assertEqual(apk.alarm_count(header + app + other, "org.other"), 7)
                    self.assertIsNone(apk.alarm_count(header + app + app, "org.app"))

    def test_aosp_wakeups(self):
        alarms = "Alarm Stats:\n  u0a22:org.other +1s running, 7 wakeups: 8 alarms\n"
        app = "  u0a15:org.app +10ms running, 1 wakeups: 2 alarms\n"
        self.assertEqual(apk.alarm_count(alarms, "org.app"), 0)
        self.assertEqual(apk.alarm_count(alarms + app, "org.app"), 1)
        self.assertIsNone(apk.alarm_count(alarms + app * 2, "org.app"))
        self.assertIsNone(apk.alarm_count(alarms * 2, "org.app"))
        empty = "  Apk org.app:\n    Service org.app.Sync:\n"
        other = "  Apk org.other:\n    Wakeup alarm other: 9 times\n"
        tags = "    Wakeup alarm *walarm*:sync: 2 times\n    Wakeup alarm refresh: 3 times\n"
        self.assertEqual(apk.battery_count(empty + other, "org.app"), 0)
        self.assertEqual(apk.battery_count(empty + tags + other, "org.app"), 5)
        self.assertIsNone(apk.battery_count(empty + "    Wakeup alarm broken", "org.app"))
        self.assertIsNone(apk.battery_count(empty * 2, "org.app"))

    @patch.object(apk.time, "sleep")
    @patch.object(apk, "device")
    def test_idle_identity_and_first_alarm(self, device, sleep):
        start = ["42", MEMINFO, "org.app", "42", "Alarm Stats:\nu0a22:org.other +1s running, 7 wakeups: 8 alarms\n", "  Apk org.app:\n"]
        end = ["Alarm Stats:\n  u0a15:org.app +1ms running, 1 wakeups: 1 alarms",
               "  Apk org.app:\n    Wakeup alarm *walarm*:sync: 1 times"]
        interval = apk.IDLE_POLL_S + 1
        for pid in ("", "43"):
            device.return_value.side_effect = start + ["org.app", pid]
            with self.assertRaises(ValueError):
                apk.candidate("phone", "org.app", idle_s=interval)
        device.return_value.side_effect = start + ["org.app", "42"] + end + ["org.app", "43"]
        with self.assertRaises(ValueError):
            apk.candidate("phone", "org.app", idle_s=interval)
        for indent in ("  ", ""):
            with self.subTest(indent=indent):
                before = "".join(indent + line for line in start[-2].splitlines(True))
                after = before + indent + "*ACTIVE* u0a15:org.app +1ms running, 1 wakeups: 1 alarms"
                battery = start[-1]
                device.return_value.side_effect = (
                    start[:-2] + [before, battery, "org.app", "42", after, battery, "org.app", "42"]
                )
                result = apk.candidate("phone", "org.app", idle_s=interval)
                self.assertEqual(result["wakeups_per_min"], 60 / interval)
                self.assertEqual(result["status"], "FAIL")
        for first, last in (("org.app\nWebView", "org.app"), ("org.app", "org.app\nWebView")):
            device.return_value.side_effect = start + [first, "42"] + start[-2:] + [last, "42"]
            result = apk.candidate("phone", "org.app", idle_s=interval)
            self.assertEqual(result["webview_processes"], 1)
            self.assertEqual(result["status"], "FAIL")

    def test_unavailable_data(self):
        self.assertIsNone(apk.alarm_count("no data", "app"))
        self.assertIsNone(apk.battery_count("Apk other:\n Wakeup alarm: 0", "app"))
        for status in ("", "VmRSS: 0 kB", "VmRSS: 1 kB\nVmRSS: 2 kB"):
            with self.assertRaises(ValueError):
                apk.parse_meminfo(" TOTAL 1 2 3 4", status)
        with self.assertRaises(ValueError):
            apk.webviews("NAME\nother", "app")
        with patch.object(apk, "device") as device:
            invoke("measure-apk", "--serial", "phone", "--package", "bad name", code=1)
            device.assert_not_called()

    @patch.object(apk, "device")
    @patch.object(apk, "wakeups", return_value={"alarm": 1, "batterystats": None})
    def test_d3_and_webview(self, wakeups, device):
        control = {"package": apk.PACKAGE, "serial": "phone", "rss_kib": 40000}
        for name, expected in (("", "MEASURED"), ("app:webview", "FAIL"),
                               ("chrome:sandboxed_process0", "FAIL"), ("WebViewZygote", "FAIL")):
            device.return_value.side_effect = ["42", MEMINFO, "NAME\norg.app\n" + name, "42"]
            result = apk.candidate("phone", "org.app", control=control)
            self.assertEqual(result["metric"], "PSS")
            self.assertEqual(result["status"], expected)
            self.assertEqual(result["webview_processes"], int(bool(name)))
        device.return_value.side_effect = ["42", MEMINFO, "org.app", "42"]
        self.assertEqual(apk.candidate("phone", "org.app")["status"], "FAIL")


class BrowserTests(unittest.TestCase):
    @staticmethod
    def events(n):
        def event(method, **params):
            return {"message": json.dumps({"message": {"method": "Network." + method,
                                                       "params": {"requestId": i, **params}}})}
        events = []
        for i in range(n + 1):
            kind = "Document" if not i else "Script"
            path = "/v1/live" if i == n else "/"
            events.extend([event("requestWillBeSent", type=kind, request={"url": "https://example.org" + path}),
                           event("responseReceived", type=kind, response={"status": 200}),
                           event("loadingFinished")])
        return events

    def test_fetched_assets_count_toward_limit(self):
        events = self.events(7)
        for i, kind, path, mime in ((5, "Fetch", "/bundle.js?v=1", "text/plain"),
                                    (6, "XHR", "/assets/module", "application/wasm"),
                                    (7, "Fetch", "/v1/live", "application/json")):
            for j in (3*i, 3*i+1):
                entry = json.loads(events[j]["message"])
                params = entry["message"]["params"]
                params["type"] = kind
                if "request" in params:
                    params["request"]["url"] = "https://example.org" + path
                else:
                    params["response"]["mimeType"] = mime
                events[j]["message"] = json.dumps(entry)
        result = web_boot.collect(events, lambda _: {"body": "ab", "base64Encoded": False})
        self.assertEqual((result["static_requests"], result["raw_bytes"]), (7, 14))
        self.assertEqual(result["status"], "FAIL")

    def test_bytes_and_limits(self):
        body = lambda key: {"body": "YWI=", "base64Encoded": True}
        for n in (6, 7):
            result = web_boot.collect(self.events(n), body)
            self.assertEqual(result["raw_bytes"], 2*n)
            self.assertGreater(result["gzip_bytes"], 0)
            self.assertEqual(result["status"], "PASS" if n == 6 else "FAIL")
        for bad in ([], self.events(1)[:2]):
            with self.assertRaises(ValueError):
                web_boot.collect(bad, body)
        huge = web_boot.collect(self.events(1), lambda _: {"body": "a"*430081, "base64Encoded": False})
        self.assertEqual(huge["status"], "FAIL")

    @patch.object(web_boot, "driver")
    def test_browser_lifecycle(self, driver):
        driver.side_effect = [{"sessionId": "test"}, {}, {}, [], {}, self.events(1),
                              {"body": "abc", "base64Encoded": False}, {}]
        receipt = invoke("web-boot-measure", "--url", "https://example.org", "--settle-s", "0")
        self.assertEqual(receipt["static_requests"], 1)
        driver.assert_called_with("DELETE", "/session/test", port=9515)


class EvidenceTests(unittest.TestCase):
    @patch.object(stats, "BOOTSTRAP_DRAWS", 200)
    def test_upper_ratio_bound(self):
        samples = {"baseline": [10]*50, "candidate": [5]*48 + [9]*2,
                   "order": stats.schedule(50), "throttled": False}
        for metric in ("web_cold_ms", "web_idle_energy"):
            result = stats.evaluate(samples, metric)
            self.assertEqual(result["p95_ratio"], .5)
            self.assertEqual(result["value"], .9)
            self.assertEqual(result["status"], "FAIL")

    def test_ratio_and_order(self):
        samples = {"baseline": [2, 200, 4], "candidate": [1, 100, 2]}
        for order in (None, ["CB", "BC", "CB"], ["BC", "BC", "CB"], ["BC"]):
            with self.assertRaises(ValueError):
                stats.summarize(dict(samples, order=order))
        summary = stats.summarize(dict(samples, order=stats.schedule(3)))
        self.assertEqual(summary["p95_ratio_ci95"], [.5, .5])
        self.assertEqual(summary["p95_ratio"], .5)
        self.assertIsNone(stats.ratio_ci95([0, 0], [0, 0]))

    @patch.object(stats, "BOOTSTRAP_DRAWS", 50)
    def test_hash_matrix_boundaries(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "sample.json"
            manifest = Path(tmp) / "matrix.json"
            for metric, value, code in (("api_ms", 5, 1), ("api_ms", 4.99, 0),
                                        ("web_cold_ms", 6, 0), ("web_cold_ms", 6.1, 1),
                                        ("apk_cold_ms", 100, 1), ("warm_deferred_ms", 200, 0)):
                data = {"cell": "phone", "metric": metric, "throttled": False,
                        "baseline": [10]*50, "candidate": [value]*50, "order": stats.schedule(50)}
                raw = json.dumps(data).encode()
                path.write_bytes(raw)
                cell = {"file": path.name, "sha256": hashlib.sha256(raw).hexdigest(),
                        "status": "PASS", "metric": metric, "throttled": False}
                matrix = {"required": ["phone"], "cells": {"phone": cell, "extra": {"status": "FAIL"}}}
                manifest.write_bytes(json.dumps(matrix).encode())
                receipt = invoke("stats", str(manifest), code=code)
                self.assertEqual(receipt["matrix"]["ignored"], ["extra"])
                self.assertEqual(list(receipt["matrix"]["cells"]), ["phone"])
                path.write_bytes(raw + b" ")
                self.assertIn("hash", invoke("stats", str(manifest), code=1)["matrix"]["details"]["phone"]["error"])

    @patch.object(stats, "BOOTSTRAP_DRAWS", 25)
    @patch.object(stats.runner, "_run")
    def test_driver_order_receipt_and_replay(self, run):
        def observe(cmd, *args, **kwargs):
            return 0, json.dumps(
                {"value": 2 if cmd[0] == "B" else 1, "throttled": False}).encode()

        run.side_effect = observe
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "pairs.json"
            args = ("paired-run", "--baseline", '["B"]', "--candidate", '["C"]',
                    "--cell", "phone", "--metric", "api_ms", "--out", str(path))
            result = invoke(*args)
            self.assertEqual([c.args[0][0] for c in run.call_args_list], list("BCCB"*25))
            self.assertEqual(result["order"], stats.schedule(50))
            raw = path.read_bytes()
            self.assertTrue(raw.startswith(b"{"))
            cell = {"metric": "api_ms", "throttled": False, "file": path.name,
                    "sha256": hashlib.sha256(raw).hexdigest()}
            self.assertEqual(stats.evaluate_matrix(["phone"], {"phone": cell}, path.parent)["status"], "PASS")
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(cli.main(list(args)), 1)
            self.assertEqual(run.call_count, 100)
            self.assertEqual(path.read_bytes(), raw)

    @patch.object(stats, "BOOTSTRAP_DRAWS", 10)
    def test_incomplete_and_throttled(self):
        for count, throttled in ((49, False), (50, True), (50, None)):
            sample = {"baseline": [1]*count, "candidate": [1]*count,
                      "throttled": throttled, "order": stats.schedule(count)}
            self.assertEqual(stats.evaluate(sample, "api_ms")["status"], "FAIL")
