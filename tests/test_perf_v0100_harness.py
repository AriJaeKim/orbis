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
        self.assertEqual(stats.evaluate_matrix(["a"], {"a": good})["status"], "PASS")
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
        result = daemon.probe(39280, "dev", 2)
        self.assertEqual(result["cpu_percent_one_core"], 25)
        self.assertEqual(result["rss_bytes"], [10, 15])
        self.assertEqual(result["binary_sha256"], hashlib.sha256(Path(__file__).read_bytes()).hexdigest())
