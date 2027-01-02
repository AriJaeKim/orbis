"""Headless live-daemon end-to-end regression suite.

Starts a real, freshly built ``fw-daemon`` on an ephemeral loopback port with a
throw-away state directory (staging mode, zero windows, only a loopback stub provider, a
redirected home directory) and drives the same HTTP surface the WebView uses.
The goal is to catch contract regressions the unit tests cannot see: the daemon
serving a broken dashboard, an auth gap, an Ad-Hoc capacity leak (driven through a loopback stub executor, never a real provider), an invented
Colab status, or a route that stopped answering structured JSON.

Binary lookup order: ``FW_DAEMON_BIN``, then ``rust/target/{debug,release}``.
Build it with ``cargo build --manifest-path rust/Cargo.toml --bin fw-daemon --locked``.
A missing override is an error. Without an override or a build the suite skips locally but fails under ``CI``.
"""

from html.parser import HTMLParser
import http.client
import http.server
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools.atlas_sources import read_stitched_index
finally:
    sys.path.pop(0)
WEB_INDEX = ROOT / "web" / "index.html"
EXE = ".exe" if os.name == "nt" else ""
STARTUP_TIMEOUT_S = 60
# Statuses that claim a live Colab runtime; a hermetic daemon must never report them.
FAKE_COLAB_STATUSES = {"running", "ready", "active", "connected", "online"}
# Hermetic Ad-Hoc executor: a loopback-only OpenAI-compatible stub registered as a native_harness target.
STUB_TARGET = "e2e-stub"
STUB_MODEL = "e2e-stub-model"
STUB_REPLY = "hermetic stub reply"


class _StubChatHandler(http.server.BaseHTTPRequestHandler):
    """Answers ``POST /v1/chat/completions`` with a fixed reply; never touches the network."""

    def do_POST(self):
        length = int(self.headers.get("Content-Length") or 0)
        self.rfile.read(length)
        body = json.dumps({
            "id": "chatcmpl-e2e", "object": "chat.completion", "model": STUB_MODEL,
            "choices": [{"index": 0, "message": {"role": "assistant", "content": STUB_REPLY},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
        }).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        pass


def find_daemon():
    explicit = os.environ.get("FW_DAEMON_BIN")
    if explicit is not None:
        binary = Path(explicit).resolve()
        if not binary.is_file():
            raise FileNotFoundError(f"FW_DAEMON_BIN does not point to a file: {binary}")
        return binary
    for profile in ("debug", "release"):
        binary = ROOT / "rust" / "target" / profile / ("fw-daemon" + EXE)
        if binary.is_file():
            return binary
    return None


def node_syntax_errors(scripts):
    """Return syntax errors for inline classic scripts using node's parser, or None without node."""
    node = shutil.which("node")
    if not node:
        return None
    program = (
        "const vm=require('node:vm');const s=JSON.parse(require('node:fs').readFileSync(0,'utf8'));"
        "const bad=[];s.forEach((src,i)=>{try{new vm.Script(src,{filename:'inline-'+i})}"
        "catch(e){bad.push('script #'+i+': '+e.message)}});console.log(JSON.stringify(bad));"
    )
    done = subprocess.run([node, "-e", program], input=json.dumps(scripts), capture_output=True, text=True,
                          encoding="utf-8", timeout=120, check=True)
    return json.loads(done.stdout)


class _ClassicScriptParser(HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.srcs = []
        self.inline = []
        self.capture = False

    def handle_data(self, data):
        if self.capture:
            self.inline.append(data)

    def handle_endtag(self, tag):
        self.capture = False

    def handle_starttag(self, tag, attrs):
        if tag.lower() != "script":
            return
        attr_map = {k.lower(): (v or "").strip() for k, v in attrs}
        script_type = attr_map.get("type", "").lower()
        if script_type and script_type not in ("text/javascript", "application/javascript"):
            return  # JSON-LD, import maps, module scripts and other non-classic payloads
        src = attr_map.get("src", "")
        self.capture = "src" not in attr_map
        if not src or src.startswith(("http://", "https://", "//")):
            return
        self.srcs.append(src if src.startswith("/") else "/" + src.lstrip("./"))


def classic_scripts(html):
    parser = _ClassicScriptParser()
    parser.feed(html)
    parser.close()
    return parser


def inline_classic_scripts(html):
    return classic_scripts(html).inline


def external_classic_script_srcs(html):
    return classic_scripts(html).srcs


class DaemonLookupTest(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.enterContext(patch(__name__ + ".ROOT", root))
        self.enterContext(patch.dict(os.environ))
        os.environ.pop("FW_DAEMON_BIN", None)
        self.explicit = root / ("selected" + EXE)
        self.debug = root / "rust" / "target" / "debug" / ("fw-daemon" + EXE)
        self.release = root / "rust" / "target" / "release" / ("fw-daemon" + EXE)
        self.release.parent.mkdir(parents=True)
        self.release.touch()

    def test_override_wins_over_newer_release(self):
        self.explicit.touch()
        os.utime(self.explicit, (1000000000, 1000000000))
        os.environ["FW_DAEMON_BIN"] = str(self.explicit)
        self.assertEqual(find_daemon(), self.explicit)

    def test_missing_override_is_an_error_even_with_release(self):
        os.environ["FW_DAEMON_BIN"] = str(self.explicit)
        with self.assertRaisesRegex(FileNotFoundError, "FW_DAEMON_BIN.*selected"):
            find_daemon()

    def test_fallback_prefers_debug_regardless_of_timestamp(self):
        self.assertEqual(find_daemon(), self.release)
        self.debug.parent.mkdir()
        self.debug.touch()
        os.utime(self.debug, (1000000000, 1000000000))
        self.assertEqual(find_daemon(), self.debug)


class LiveDaemonTest(unittest.TestCase):
    proc = None
    port = 0
    token = ""
    tmp = None
    stub = None

    @classmethod
    def setUpClass(cls):
        binary = find_daemon()
        if binary is None:
            message = "fw-daemon binary not built (cargo build --manifest-path rust/Cargo.toml --bin fw-daemon --locked)"
            if os.environ.get("CI"):
                raise AssertionError(message)
            raise unittest.SkipTest(message)
        cls.tmp = Path(tempfile.mkdtemp(prefix="fw-live-e2e-"))
        try:
            cls._start(binary)
        except BaseException:
            cls.tearDownClass()
            raise

    @classmethod
    def _start(cls, binary):
        state = cls.tmp / "state"
        home = cls.tmp / "home"
        state.mkdir()
        home.mkdir()
        config = cls.tmp / "config.json"
        # Ephemeral HTTP port; schedules on so the catalog route is live. No harness, so no provider can run.
        cls.stub = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _StubChatHandler)
        cls.stub.daemon_threads = True
        threading.Thread(target=cls.stub.serve_forever, daemon=True).start()
        stub_url = "http://127.0.0.1:%d" % cls.stub.server_address[1]
        config.write_text(json.dumps({
            "daemon_http": {"enabled": True, "port": 0},
            "daemon_schedules": {"enabled": True},
            # The only executor is the loopback stub above, so no real provider or API can be called.
            "native_harness": {"enabled": True, "request_timeout_s": 20, "targets": {
                STUB_TARGET: {"kind": "openai_compatible_local", "base_url": stub_url, "model": STUB_MODEL}}},
        }), encoding="utf-8")
        env = {k: v for k, v in os.environ.items()
               if not k.upper().endswith(("_API_KEY", "_TOKEN", "_SECRET"))}
        env.update(HOME=str(home), USERPROFILE=str(home), APPDATA=str(home / "AppData"),
                   LOCALAPPDATA=str(home / "Local"), XDG_CONFIG_HOME=str(home / ".config"),
                   XDG_DATA_HOME=str(home / ".local"), XDG_CACHE_HOME=str(home / ".cache"))
        cls.log = open(cls.tmp / "daemon.log", "wb")
        cls.proc = subprocess.Popen(
            [str(binary), "--run", "--staging", "--state-dir", str(state), "--port", "0",
             "--config", str(config), "--web-index", str(WEB_INDEX)],
            stdin=subprocess.DEVNULL, stdout=cls.log, stderr=subprocess.STDOUT, env=env,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        api = state / "local-api.json"
        deadline = time.monotonic() + STARTUP_TIMEOUT_S
        while time.monotonic() < deadline:
            if cls.proc.poll() is not None:
                raise AssertionError("fw-daemon exited early with %s\n%s" % (cls.proc.returncode, cls._log_tail()))
            try:
                info = json.loads(api.read_text(encoding="utf-8"))
                cls.port, cls.token = int(info["http_port"]), info["token"]
                status, _, _ = cls._raw("GET", "/healthz")
                if status == 200:
                    return
            except (OSError, ValueError, KeyError):
                pass
            time.sleep(0.2)
        raise AssertionError("fw-daemon did not become healthy\n" + cls._log_tail())

    @classmethod
    def _log_tail(cls):
        try:
            cls.log.flush()
            return (cls.tmp / "daemon.log").read_text(encoding="utf-8", errors="replace")[-2000:]
        except OSError:
            return ""

    @classmethod
    def tearDownClass(cls):
        if cls.proc is not None and cls.proc.poll() is None:
            cls.proc.terminate()
            try:
                cls.proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                cls.proc.kill()
                cls.proc.wait(timeout=15)
        if getattr(cls, "log", None):
            cls.log.close()
        if cls.stub is not None:
            cls.stub.shutdown()
            cls.stub.server_close()
            cls.stub = None
        if cls.tmp is not None:
            for _ in range(20):  # Windows can hold the state directory briefly after exit.
                try:
                    shutil.rmtree(cls.tmp)
                    break
                except OSError:
                    time.sleep(0.25)
            cls.tmp = None

    # -- HTTP helpers ---------------------------------------------------------------------------------
    @classmethod
    def _raw(cls, method, path, body=None, headers=None, timeout=30):
        conn = http.client.HTTPConnection("127.0.0.1", cls.port, timeout=timeout)
        try:
            data = None if body is None else (body if isinstance(body, bytes) else json.dumps(body).encode())
            hdrs = dict(headers or {})
            if data is not None:
                hdrs.setdefault("Content-Type", "application/json")
            conn.request(method, path, body=data, headers=hdrs)
            resp = conn.getresponse()
            return resp.status, dict((k.lower(), v) for k, v in resp.getheaders()), resp.read()
        finally:
            conn.close()

    def call(self, method, path, body=None, auth=True):
        headers = {"Authorization": "Bearer " + self.token} if auth else {}
        status, _, raw = self._raw(method, path, body, headers)
        try:
            return status, json.loads(raw.decode("utf-8")) if raw else None
        except ValueError:
            self.fail("%s %s returned non-JSON (HTTP %s): %r" % (method, path, status, raw[:200]))

    def error_code(self, payload):
        self.assertIsInstance(payload, dict)
        err = payload.get("error")
        self.assertIsInstance(err, dict, payload)
        return err.get("code")

    # -- a) health + dashboard ------------------------------------------------------------------------
    def test_a_healthz_and_dashboard_html(self):
        status, health = self.call("GET", "/healthz", auth=False)
        self.assertEqual(status, 200)
        self.assertIs(health["ok"], True)
        self.assertEqual(health["environment"], "staging")
        self.assertEqual(health["pid"], self.proc.pid)

        status, headers, raw = self._raw("GET", "/")
        self.assertEqual(status, 200)
        self.assertIn("text/html", headers["content-type"])
        self.assertEqual(headers.get("x-content-type-options"), "nosniff")
        html = raw.decode("utf-8")
        # Match the compiler's tag indentation and critical sheet, retaining
        # every other byte (including CRLF and text indentation).
        unversioned, versions = re.subn(r"\?v=[0-9a-f]{16}(?=\")", "", html)
        self.assertGreater(versions, 0)
        css_status, _, css = self._raw("GET", "/assets/bundles/boot.css")
        self.assertEqual(css_status, 200)
        compact = re.sub(r"(?m)^ +(?=<)", "", read_stitched_index(ROOT))
        link = '<link id="fwBootStyle" rel="stylesheet" href="/assets/bundles/boot.css">'
        style = '<style id="fwBootStyle">' + css.decode("utf-8") + "</style>"
        self.assertIn(style, unversioned)
        self.assertEqual(unversioned, compact.replace(link, style, 1))
        frame_status, frame_headers, _ = self._raw("GET", "/assets/preview-frame.html")
        self.assertEqual(frame_status, 200)
        self.assertIn("sandbox allow-scripts; frame-ancestors 'self'", frame_headers["content-security-policy"])
        self.assertIn("script-src 'unsafe-inline'", frame_headers["content-security-policy"])
        self.assertNotIn("script-src 'unsafe-inline'", headers["content-security-policy"])
        self.assertTrue(html.lstrip().lower().startswith("<!doctype html"))
        self.assertIn("<title>Orbis</title>", html)
        for tab in ("home", "chats", "work", "fleet"):
            self.assertIn('data-tab="%s"' % tab, html, "Orbis tab %s missing" % tab)
        self.assertIn('id="openSettingsBtn"', html)
        # Work and Usage reuse the project and monitor panels. Orbit stays inside Fleet.
        for panel in ("quotas", "monitor", "constellation"):
            self.assertIn('id="tab-%s"' % panel, html)
        for route in ("usage", "constellation"):
            self.assertNotIn('data-tab="%s"' % route, html)
            self.assertIn('data-system-route="%s"' % route, html)
        for script_id in ("fwNetwork", "fwVisibleTimers", "chatContextScript"):
            self.assertIn('<script id="%s"' % script_id, html)
        scripts = inline_classic_scripts(html)
        for src in external_classic_script_srcs(html):
            s_status, s_headers, s_raw = self._raw("GET", src)
            self.assertEqual(s_status, 200, f"failed to fetch classic script {src}")
            self.assertIn("javascript", s_headers.get("content-type", "").lower(), src)
            scripts.append(s_raw.decode("utf-8"))
        self.assertGreater(len(scripts), 20)
        errors = node_syntax_errors(scripts)
        if errors is None:
            if os.environ.get("CI"):
                self.fail("node is required for the inline script syntax check")
            self.skipTest("node not installed; inline script syntax check skipped")
        self.assertEqual(errors, [])

    # -- b) auth + projects + provider enforcement ----------------------------------------------------
    def test_b_auth_projects_and_assigned_provider_routing(self):
        status, auth = self.call("GET", "/v1/auth/status", auth=False)
        self.assertEqual((status, auth["enabled"], auth["authenticated"]), (200, False, False))

        for path in ("/v1/projects", "/v1/adhoc", "/v1/threads", "/v1/schedules"):
            self.assertEqual(self.call("GET", path, auth=False)[0], 401, path)
        bad = self._raw("GET", "/v1/projects", headers={"Authorization": "Bearer wrong-token"})
        self.assertEqual(bad[0], 401)

        # The dashboard's session cookie (HttpOnly, SameSite=Strict) authenticates API calls.
        _, headers, _ = self._raw("GET", "/")
        cookie = headers["set-cookie"]
        self.assertIn("HttpOnly", cookie)
        self.assertIn("SameSite=Strict", cookie)
        pair = cookie.split(";", 1)[0]
        self.assertEqual(self._raw("GET", "/v1/projects", headers={"Cookie": pair})[0], 200)

        status, listing = self.call("GET", "/v1/projects")
        self.assertEqual(status, 200)
        self.assertEqual(listing["projects"], [])

        # Aliases canonicalise: "Claude Code" -> claude, "agy" -> gemini.
        status, created = self.call("POST", "/v1/projects",
                                    {"id": "e2e-enforce", "name": "Enforce", "providers": ["Claude Code", "agy"]})
        self.assertEqual(status, 201, created)
        project = created["project"]
        self.assertEqual(project["providers"], ["claude", "gemini"])
        self.assertEqual(project["mainThreadId"], "proj_e2e-enforce")
        try:
            self.assertEqual(self.call("GET", "/v1/projects/e2e-enforce")[1]["project"]["name"], "Enforce")
            self.assertEqual(self.call("GET", "/v1/projects")[1]["projects"][0]["id"], "e2e-enforce")

            status, dup = self.call("POST", "/v1/projects", {"id": "e2e-enforce", "name": "again"})
            self.assertEqual((status, self.error_code(dup)), (409, "duplicate_project"))
            for providers in (["Bad Provider!"], ["auto", "codex"], "claude"):
                status, rejected = self.call("POST", "/v1/projects",
                                             {"id": "e2e-bad", "name": "Bad", "providers": providers})
                self.assertEqual((status, self.error_code(rejected)), (400, "invalid_project_provider"), providers)
            self.assertEqual(self.call("GET", "/v1/projects/e2e-bad")[0], 404)

            # Assignment is enforced where work is routed: a delegate on an unassigned provider is refused
            # before anything can launch; an assigned provider is never rejected for that reason.
            status, denied = self.call("POST", "/v1/delegates", {
                "parent_thread_id": project["mainThreadId"], "provider": "codex", "model": "gpt-5", "prompt": "x"})
            self.assertEqual((status, self.error_code(denied)), (403, "project_provider_not_assigned"))
            for alias in ("openai codex", "CODEX"):
                status, denied = self.call("POST", "/v1/delegates", {
                    "parent_thread_id": project["mainThreadId"], "provider": alias, "model": "gpt-5", "prompt": "x"})
                self.assertEqual((status, self.error_code(denied)), (403, "project_provider_not_assigned"), alias)
        finally:
            self.assertEqual(self.call("DELETE", "/v1/projects/e2e-enforce")[0], 200)
        self.assertEqual(self.call("GET", "/v1/projects/e2e-enforce")[0], 404)
        self.assertEqual(self.call("GET", "/v1/projects")[1]["projects"], [])

    # -- c) ad-hoc ------------------------------------------------------------------------------------
    def test_c_adhoc_round_trip_has_no_capacity_or_conflict_leak(self):
        prefix = "/v1/adhoc"
        status, empty = self.call("GET", prefix)
        self.assertEqual(status, 200, prefix)
        self.assertIs(empty["ok"], True)
        self.assertEqual(empty["threads"], [])
        self.assertEqual(empty["counts"]["total"], 0)
        self.assertEqual(empty["active_workers"], 0)
        self.assertGreaterEqual(empty["max_concurrent"], 1)
        self.assertEqual(self.call("GET", prefix, auth=False)[0], 401)

        # Far more creates than max_concurrent: a leaked slot would surface as 429, a stuck record as 409.
        for attempt in range(empty["max_concurrent"] * 2):
            status, reply = self.call("POST", prefix, {"prompt": "hermetic e2e %d" % attempt,
                                                       "provider": STUB_TARGET, "model": STUB_MODEL})
            self.assertEqual(status, 202, "%s attempt %d: %s" % (prefix, attempt, reply))
            thread = reply["thread"]
            self.assertIs(reply["ad_hoc"], True)
            done = self._await_terminal(prefix, thread["id"])
            self.assertEqual(done["ok"], True)
            self.assertEqual(done["thread"]["status"], "completed", done)
            self.assertEqual(done["thread"]["reply"], STUB_REPLY)
            self.assertEqual(self.call("DELETE", "%s/%s" % (prefix, thread["id"]))[1]["dismissed"], True)
            self.assertEqual(self.call("GET", "%s/%s" % (prefix, thread["id"]))[0], 404)

        status, after = self.call("GET", prefix)
        self.assertEqual((after["counts"]["running"], after["active_workers"]), (0, 0))
        self.assertEqual(after["threads"], [])

        status, missing = self.call("GET", prefix + "/adhoc_missing")
        self.assertEqual((status, self.error_code(missing)), (404, "not_found"))
        status, missing = self.call("DELETE", prefix + "/adhoc_missing")
        self.assertEqual((status, self.error_code(missing)), (404, "not_found"))
        for body in (b"", b"{not json", {"prompt": 5}, {"nope": True}):
            status, bad = self.call("POST", prefix, body)
            self.assertEqual(status, 400, (prefix, body))
            self.assertIn(self.error_code(bad), ("empty_body", "invalid_json", "invalid_request"))

    def _await_terminal(self, prefix, thread_id):
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:
            status, reply = self.call("GET", "%s/%s" % (prefix, thread_id))
            if status == 200 and reply["thread"]["status"] not in ("running", "queued", "starting"):
                return reply
            time.sleep(0.25)
        self.fail("ad-hoc thread %s never reached a terminal state" % thread_id)

    # -- d) colab -------------------------------------------------------------------------------------
    def test_d_colab_status_is_honest(self):
        status, colab = self.call("GET", "/v1/colab/status")
        self.assertEqual(status, 200)
        self.assertEqual(colab["schema_version"], 1)
        self.assertIsInstance(colab["status"], str)
        self.assertNotIn(colab["status"].lower(), FAKE_COLAB_STATUSES,
                         "a daemon with no Colab runtime must not claim one is running")
        # Usage is unknown without a runtime: null is honest, an invented number is not.
        for key in ("settled_cu", "daily_settled_cu", "model", "gpu_tier", "idle_timeout_s"):
            self.assertIsNone(colab[key], "%s must stay null without a Colab runtime" % key)
        for key in ("cap_cu", "daily_cu_cap"):
            self.assertIsInstance(colab[key], (int, float), key)
            self.assertGreater(colab[key], 0, key)
        self.assertIs(colab["always_active"], False)
        self.assertEqual(self.call("GET", "/v1/colab/status", auth=False)[0], 401)

    # -- e) schedules + loops -------------------------------------------------------------------------
    def test_e_schedules_and_loop_catalog(self):
        status, sched = self.call("GET", "/v1/schedules")
        self.assertEqual(status, 200)
        self.assertEqual(sched["schedules"], [])
        self.assertEqual(sched["counts"], {"total": 0, "active": 0, "paused": 0, "completed": 0})

        status, catalog = self.call("GET", "/v1/loops/catalog")
        self.assertEqual(status, 200)
        groups = catalog["groups"]
        self.assertIsInstance(groups, dict)
        entries = [entry for group in groups.values() for entry in group]
        self.assertGreater(len(entries), 0)
        ids = [entry["id"] for entry in entries]
        self.assertEqual(len(ids), len(set(ids)), "duplicate loop ids")
        for name, group in groups.items():
            for entry in group:
                self.assertEqual(entry["category"], name)
                for key in ("id", "name", "description", "cadence", "default_cadence"):
                    self.assertTrue(entry[key], "%s.%s" % (entry["id"], key))
                # A fresh install only runs the loops that ship enabled and never records an opt-in.
                self.assertIs(entry["enabled"], entry["default_enabled"], entry["id"])
                self.assertIs(entry["opted_in"], False, entry["id"])
        self.assertEqual(self.call("GET", "/v1/loops/catalog", auth=False)[0], 401)

    # -- f) rag + models ------------------------------------------------------------------------------
    def test_f_rag_query_and_model_routes_are_structured(self):
        # The hermetic state directory has no RAG index: the daemon must say "unavailable", never invent hits.
        status, rag = self.call("POST", "/v1/rag/query", {"query": "hello"})
        if status == 200:
            self.assertIs(rag["ok"], True)
            self.assertEqual(rag["query"], "hello")
            self.assertEqual(rag["hit_count"], len(rag["hits"]))
        else:
            self.assertEqual((status, self.error_code(rag)), (503, "rag_query_unavailable"))
        for bad, code in (({}, "invalid_request"), ({"query": "  "}, "invalid_query"),
                          ({"query": "x", "project_id": "../escape"}, "invalid_project_id"),
                          (b"{not json", "invalid_json")):
            status, reply = self.call("POST", "/v1/rag/query", bad)
            self.assertEqual((status, self.error_code(reply)), (400, code), bad)
        status, reply = self.call("GET", "/v1/rag/query")
        self.assertEqual((status, self.error_code(reply)), (400, "invalid_query"))
        status, reply = self.call("DELETE", "/v1/rag/query")
        self.assertEqual((status, self.error_code(reply)), (405, "method_not_allowed"))
        self.assertEqual(self.call("POST", "/v1/rag/query", {"query": "x"}, auth=False)[0], 401)

        status, catalog = self.call("GET", "/v1/models/catalog")
        self.assertEqual(status, 200)
        self.assertEqual(catalog["schema_version"], 1)
        self.assertIsInstance(catalog["providers"], list)
        for provider in catalog["providers"]:
            self.assertTrue(provider["provider"])
            self.assertIsInstance(provider["models"], list)
            for model in provider["models"]:
                self.assertTrue(model["id"])
        status, registry = self.call("GET", "/v1/models/registry")
        self.assertEqual(status, 200)
        self.assertEqual(registry["schema_version"], 1)
        self.assertIsInstance(registry["models"], list)
        for model in registry["models"]:
            self.assertTrue(model["model_id"] and model["provider_id"])
        self.assertEqual(self.call("GET", "/v1/models/catalog", auth=False)[0], 401)

    # -- teardown contract ----------------------------------------------------------------------------
    def test_z_daemon_is_still_alive_and_logged_no_panic(self):
        self.assertIsNone(self.proc.poll(), "daemon died during the suite\n" + self._log_tail())
        self.assertNotIn("panicked", self._log_tail())
        self.assertEqual(self.call("GET", "/healthz", auth=False)[0], 200)


def load_tests(loader, tests, pattern):
    # Include the named matrix in test_*.py discovery and the native Windows Smoke shard.
    if __package__:
        from . import rich_media_security_matrix
    else:
        import rich_media_security_matrix
    tests.addTests(loader.loadTestsFromModule(rich_media_security_matrix))
    return tests


if __name__ == "__main__":
    unittest.main(verbosity=2)
