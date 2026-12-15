"""Isolated native daemon fixture. Set FW_E2E_REQUIRE_BINARY to forbid skips."""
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


class LiveDaemonCase(unittest.TestCase):
    instance = None
    process = None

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
                kwargs["creationflags"] = getattr(subprocess, "CREATE_NO_WINDOW", 0)
            else:
                kwargs["start_new_session"] = True
            self.process = subprocess.Popen(
                [str(self.binary), "--run", "--staging", "--state-dir", str(self.state),
                 "--config", str(self.config), "--port", "0"],
                **kwargs,
            )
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
        if self.process and self.process.poll() is None:
            if os.name == "nt":
                subprocess.run(
                    ["taskkill", "/PID", str(self.process.pid), "/T", "/F"],
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
                    check=False,
                )
            else:
                try:
                    os.killpg(self.process.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
            try:
                self.process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                if os.name != "nt":
                    try:
                        os.killpg(self.process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                self.process.kill()
                self.process.wait(timeout=15)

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
