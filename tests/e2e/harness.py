"""Isolated native daemon fixture. Set FW_E2E_REQUIRE_BINARY to forbid skips."""
import ctypes
from ctypes import wintypes
import http.client
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))
from tools.rust_live_cutover_smoke import child_env
sys.path.pop(0)


def daemon_binary():
    if "FW_DAEMON_BIN" in os.environ:
        binary = Path(os.environ["FW_DAEMON_BIN"]).resolve()
        if not binary.is_file():
            raise FileNotFoundError(binary)
        return binary
    name = "fw-daemon.exe" if os.name == "nt" else "fw-daemon"
    for profile in ("debug", "release"):
        binary = ROOT / "rust" / "target" / profile / name
        if binary.is_file():
            return binary
    message = "Missing fw-daemon. Run cargo build --manifest-path rust/Cargo.toml --bin fw-daemon --locked"
    if "FW_E2E_REQUIRE_BINARY" in os.environ:
        raise FileNotFoundError(message)
    raise unittest.SkipTest(message)


def _create_win_job():
    if os.name != "nt":
        return None
    kernel32 = ctypes.windll.kernel32
    kernel32.CreateJobObjectW.restype = wintypes.HANDLE
    job = kernel32.CreateJobObjectW(None, None)
    if not job:
        return None
    class _Basic(ctypes.Structure):
        _fields_ = [
            ("PerProcessUserTimeLimit", ctypes.c_int64), ("PerJobUserTimeLimit", ctypes.c_int64),
            ("LimitFlags", wintypes.DWORD), ("MinimumWorkingSetSize", ctypes.c_size_t),
            ("MaximumWorkingSetSize", ctypes.c_size_t), ("ActiveProcessLimit", wintypes.DWORD),
            ("Affinity", ctypes.c_size_t), ("PriorityClass", wintypes.DWORD),
            ("SchedulingClass", wintypes.DWORD),
        ]
    class _Io(ctypes.Structure):
        _fields_ = [(n, ctypes.c_uint64) for n in ("r", "w", "o", "rt", "wt", "ot")]
    class _Ext(ctypes.Structure):
        _fields_ = [
            ("BasicLimitInformation", _Basic), ("IoInfo", _Io),
            ("ProcessMemoryLimit", ctypes.c_size_t), ("JobMemoryLimit", ctypes.c_size_t),
            ("PeakProcessMemoryUsed", ctypes.c_size_t), ("PeakJobMemoryUsed", ctypes.c_size_t),
        ]
    info = _Ext()
    info.BasicLimitInformation.LimitFlags = 0x2000  # JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    if not kernel32.SetInformationJobObject(job, 9, ctypes.byref(info), ctypes.sizeof(info)):
        kernel32.CloseHandle(job)
        return None
    return job


class LiveDaemonCase(unittest.TestCase):
    instance = None
    process = None
    _job = None

    def setUp(self):
        self.binary = daemon_binary()
        temp = tempfile.TemporaryDirectory(prefix="daemon-e2e-")
        self.addCleanup(self.cleanup_home, temp)
        self.root = Path(temp.name)
        self.state = self.root / "state"
        self.state.mkdir()
        self.home = self.root / "home"
        self.home.mkdir()
        self.config = self.root / "config.json"
        self.config.write_text(json.dumps({
            "daemon_http": {"enabled": True, "port": 0},
            "daemon_schedules": {"enabled": True},
        }), encoding="utf-8")
        self.log = self.root / "daemon.log"
        self.addCleanup(self.stop)  # Also runs when startup fails.
        self.start()

    @staticmethod
    def cleanup_home(temp):
        # Windows may briefly retain the working directory of a finished probe.
        deadline = time.monotonic() + 5
        while True:
            try:
                temp.cleanup()
                return
            except PermissionError:
                if os.name != "nt" or time.monotonic() >= deadline:
                    raise
                time.sleep(0.25)

    def start(self):
        env = child_env(str(self.home))
        env.update(TEMP=str(self.root), TMP=str(self.root), TMPDIR=str(self.root))
        with self.log.open("ab") as log:
            kwargs = {
                "cwd": self.home,
                "env": env,
                "stdin": subprocess.DEVNULL,
                "stdout": log,
                "stderr": subprocess.STDOUT,
            }
            if os.name == "nt":
                kwargs["creationflags"] = getattr(subprocess, "CREATE_NO_WINDOW", 0) | 0x00000004
            else:
                kwargs["start_new_session"] = True
            self.process = subprocess.Popen(
                [str(self.binary), "--run", "--staging", "--state-dir", str(self.state),
                 "--config", str(self.config), "--port", "0"],
                **kwargs,
            )
            if os.name == "nt":
                job = _create_win_job()
                proc_h = wintypes.HANDLE(int(self.process._handle))
                if not job or not ctypes.windll.kernel32.AssignProcessToJobObject(job, proc_h):
                    if job:
                        ctypes.windll.kernel32.CloseHandle(job)
                    self.process.kill()
                    self.process.wait(timeout=15)
                    self.process = None
                    raise OSError("Failed to bind fw-daemon to Windows Job Object")
                self._job = job
                status = ctypes.windll.ntdll.NtResumeProcess(proc_h)
                if status != 0:
                    self.stop()
                    raise OSError(f"NtResumeProcess failed with NTSTATUS 0x{status & 0xffffffff:08x}")
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline and self.process.poll() is None:
            try:
                info = json.loads((self.state / "local-api.json").read_text(encoding="utf-8"))
                if info["instance"] != self.instance:
                    self.port = info["http_port"]
                    self.token = info["token"]
                    self.get("/v1/health")
                    self.instance = info["instance"]
                    return
            except (OSError, KeyError, json.JSONDecodeError, http.client.HTTPException):
                pass  # Endpoint publication can race the first connection.
            time.sleep(0.1)
        tail = self.log.read_text(encoding="utf-8", errors="replace")[-1500:]
        self.fail(f"Daemon failed readiness (exit={self.process.poll()}): {tail}")

    def stop(self):
        proc = self.process
        job = self._job
        self.process = None
        self._job = None
        if os.name == "nt":
            if job:
                ctypes.windll.kernel32.CloseHandle(job)
            if proc is not None:
                subprocess.run(
                    ["taskkill", "/PID", str(proc.pid), "/T", "/F"],
                    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0), check=False,
                )
                if proc.poll() is None:
                    try:
                        proc.wait(timeout=15)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait(timeout=15)
            return
        if proc is None:
            return
        if proc.poll() is None:
            try:
                os.killpg(proc.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                pass
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        if proc.poll() is None:
            proc.kill()
            proc.wait(timeout=15)

    def restart(self):
        self.stop()
        self.start()

    def get(self, path):
        return self.request("GET", path)

    def post(self, path, body):
        return self.request("POST", path, json.dumps(body))

    def request(self, method, path, body=None, *, auth=True, expected=200):
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=30)
        try:
            headers = {"Content-Type": "application/json"}
            if auth:
                headers["Authorization"] = f"Bearer {self.token}"
            conn.request(method, path, body, headers)
            response = conn.getresponse()
            self.assertEqual(response.status, expected, f"{method} {path}")
            self.assertEqual(response.headers.get_content_type(), "application/json", path)
            data = json.loads(response.read())
            self.assertIsInstance(data, dict, path)
            return data
        finally:
            conn.close()
