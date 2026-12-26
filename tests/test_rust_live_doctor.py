"""Unit tests for tools/rust_live_doctor.py.

    python -I -X utf8 -m unittest tests/test_rust_live_doctor.py
"""

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import io
import json
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import shutil
import socket
import string
import sys
import tempfile
import threading
import unittest
from unittest import mock

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
import rust_live_doctor as doctor  # noqa: E402


def _write_file(path: Path, data: bytes | str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(data, bytes):
        path.write_bytes(data)
    else:
        path.write_text(data, encoding="utf-8", newline="\n")
    return path


def _make_healthy_env(
    root: Path,
    *,
    use_exe: bool = False,
    mcp_key: str = "fleet-watch",
) -> tuple[Path, Path]:
    home = root / "home"
    install_dir = root / "bin"
    install_dir.mkdir(parents=True, exist_ok=True)
    suffix = ".exe" if use_exe else ""

    for name in doctor.REQUIRED_BINARIES:
        bin_path = _write_file(install_dir / f"{name}{suffix}", b"#!/bin/sh\necho ok\n")
        if os.name != "nt":
            os.chmod(bin_path, 0o755)

    settings = {
        "hooks": {
            "PreToolUse": [
                {
                    "matcher": "Bash",
                    "hooks": [
                        {
                            "type": "command",
                            "command": f"{install_dir / ('fw-hook-shim' + suffix)} pre-tool",
                        }
                    ],
                }
            ],
            "Stop": [
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": f"{install_dir / ('fw-hook-shim' + suffix)} stop",
                        }
                    ]
                }
            ],
        }
    }
    _write_file(home / ".claude" / "settings.json", json.dumps(settings, indent=2))

    claude_json = {
        "mcpServers": {
            mcp_key: {
                "command": str(install_dir / f"fw-mcp{suffix}"),
                "args": ["--stdio"],
            }
        }
    }
    _write_file(home / ".claude.json", json.dumps(claude_json, indent=2))
    return home, install_dir


def _run_cli(argv: list[str]) -> tuple[int, str, str]:
    out = io.StringIO()
    err = io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        code = doctor.main(argv)
    return code, out.getvalue(), err.getvalue()


READY_OK_BODY = json.dumps(
    {"schema_version": 1, "ready": True, "ready_reason": "fresh", "snapshot_age_s": 1.5}
).encode("utf-8")


class _ReadyServer:
    def __init__(
        self,
        status_code: int = 200,
        body: bytes = b'{"schema_version":1,"ready":true}',
        *,
        location: str | None = None,
    ) -> None:
        self.status_code = status_code
        self.body = body
        self.paths_seen: list[str] = []
        parent = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802
                parent.paths_seen.append(self.path)
                self.send_response(parent.status_code)
                if location is not None:
                    self.send_header("Location", location)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(parent.body)))
                self.end_headers()
                self.wfile.write(parent.body)

            def log_message(self, format: str, *args: object) -> None:  # noqa: A002
                return

        self._server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def __enter__(self) -> _ReadyServer:
        self._thread.start()
        return self

    def __exit__(self, *exc: object) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=2)


class RustLiveDoctorTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="fw-rust-doc-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_healthy_pass_bare_and_exe_and_deterministic_json(self) -> None:
        for use_exe in (False, True):
            sub = self.tmp / ("exe" if use_exe else "bare")
            home, install_dir = _make_healthy_env(sub, use_exe=use_exe, mcp_key="cuw")
            code1, out1, err1 = _run_cli(
                ["--home", str(home), "--install-dir", str(install_dir), "--json"]
            )
            code2, out2, err2 = _run_cli(
                ["--home", str(home), "--install-dir", str(install_dir), "--json"]
            )
            self.assertEqual(code1, 0, out1 + err1)
            self.assertEqual(code2, 0)
            self.assertEqual(out1, out2, "JSON output must be byte-for-byte deterministic")
            self.assertEqual(err1, "")
            data = json.loads(out1)
            self.assertEqual(data["overall"], "pass")
            self.assertEqual(data["checks"]["binaries"]["status"], "pass")
            self.assertEqual(data["checks"]["claude_hooks"]["rust_hook_count"], 2)
            self.assertEqual(data["checks"]["claude_hooks"]["legacy_python_hook_count"], 0)
            self.assertEqual(data["checks"]["claude_mcp"]["rust_mcp_count"], 1)
            self.assertEqual(data["checks"]["manifest"]["status"], "skipped")
            self.assertEqual(data["checks"]["daemon_probe"]["status"], "skipped")

        # Human summary mode
        home, install_dir = _make_healthy_env(self.tmp / "human")
        code, out, err = _run_cli(["--home", str(home), "--install-dir", str(install_dir)])
        self.assertEqual(code, 0)
        self.assertEqual(err, "")
        self.assertIn("PASS", out)
        self.assertIn("[PASS] binaries (4/4 ok)", out)
        self.assertIn("[SKIPPED] daemon_probe", out)

    def test_binaries_failures(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "missing-bin")
        (install_dir / "fw-mcp").unlink()
        report, code = doctor.run_doctor(home=home, install_dir=install_dir)
        self.assertEqual(code, 1)
        self.assertEqual(report["checks"]["binaries"]["status"], "fail")
        self.assertEqual(report["checks"]["binaries"]["binaries"]["fw-mcp"]["reason"], "missing")

        # Empty binary
        home2, install_dir2 = _make_healthy_env(self.tmp / "empty-bin")
        (install_dir2 / "fw-daemon").write_bytes(b"")
        report2, code2 = doctor.run_doctor(home=home2, install_dir=install_dir2)
        self.assertEqual(code2, 1)
        self.assertEqual(
            report2["checks"]["binaries"]["binaries"]["fw-daemon"]["reason"], "empty_file"
        )

        # Missing install dir
        report3, code3 = doctor.run_doctor(home=home2, install_dir=self.tmp / "does-not-exist")
        self.assertEqual(code3, 1)
        self.assertEqual(report3["checks"]["binaries"]["reason"], "install_dir_missing")

        # Non-executable binary
        home4, install_dir4 = _make_healthy_env(self.tmp / "noexec-bin")
        with mock.patch("os.access", return_value=False):
            report4, code4 = doctor.run_doctor(home=home4, install_dir=install_dir4)
        self.assertEqual(code4, 1)
        self.assertEqual(
            report4["checks"]["binaries"]["binaries"]["fleet-watch"]["reason"], "not_executable"
        )

    def test_claude_hooks_legacy_and_corrupt(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "legacy-hook")
        settings = {
            "hooks": {
                "PreToolUse": [
                    {
                        "hooks": [
                            {"type": "command", "command": "fw-hook-shim pre-tool"},
                            {"type": "command", "command": "python3 /opt/fw/usage_hook.py"},
                        ]
                    }
                ]
            }
        }
        _write_file(home / ".claude" / "settings.json", json.dumps(settings))
        report, code = doctor.run_doctor(home=home, install_dir=install_dir)
        self.assertEqual(code, 1)
        hooks = report["checks"]["claude_hooks"]
        self.assertEqual(hooks["status"], "fail")
        self.assertEqual(hooks["reason"], "legacy_python_hooks_present")
        self.assertEqual(hooks["rust_hook_count"], 1)
        self.assertEqual(hooks["legacy_python_hook_count"], 1)

        # Corrupt JSON
        _write_file(home / ".claude" / "settings.json", "{not-json")
        report_bad, code_bad = doctor.run_doctor(home=home, install_dir=install_dir)
        self.assertEqual(code_bad, 1)
        self.assertTrue(report_bad["checks"]["claude_hooks"]["reason"].startswith("invalid_json"))

        # Missing file
        (home / ".claude" / "settings.json").unlink()
        report_miss, code_miss = doctor.run_doctor(home=home, install_dir=install_dir)
        self.assertEqual(code_miss, 1)
        self.assertEqual(report_miss["checks"]["claude_hooks"]["reason"], "missing")

    def test_claude_mcp_legacy_missing_and_corrupt(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "legacy-mcp")
        _write_file(
            home / ".claude.json",
            json.dumps(
                {
                    "mcpServers": {
                        "cuw": {
                            "command": "python",
                            "args": ["usage-ledger/scripts/collab_mcp.py"],
                        }
                    }
                }
            ),
        )
        report, code = doctor.run_doctor(home=home, install_dir=install_dir)
        self.assertEqual(code, 1)
        mcp = report["checks"]["claude_mcp"]
        self.assertEqual(mcp["status"], "fail")
        self.assertEqual(mcp["reason"], "legacy_python_mcp_entry")
        self.assertEqual(mcp["legacy_python_mcp_count"], 1)

        # Missing fleet-watch/cuw entry
        _write_file(
            home / ".claude.json",
            json.dumps({"mcpServers": {"other-tool": {"command": "other-bin"}}}),
        )
        report2, code2 = doctor.run_doctor(home=home, install_dir=install_dir)
        self.assertEqual(code2, 1)
        self.assertEqual(report2["checks"]["claude_mcp"]["reason"], "no_fleet_watch_mcp_entry")

        # Corrupt JSON
        _write_file(home / ".claude.json", "[1, 2, 3]")
        report3, code3 = doctor.run_doctor(home=home, install_dir=install_dir)
        self.assertEqual(code3, 1)
        self.assertIn("invalid_schema", report3["checks"]["claude_mcp"]["reason"])

    def test_manifest_verification_list_and_dict_and_failures(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "manifest-ok")
        b1 = _write_file(self.tmp / "manifest-ok" / "bk" / "settings.bak", b'{"hooks":{}}\n')
        b2 = _write_file(self.tmp / "manifest-ok" / "bk" / "claude.bak", b'{"mcpServers":{}}\n')
        h1 = hashlib.sha256(b1.read_bytes()).hexdigest()
        h2 = hashlib.sha256(b2.read_bytes()).hexdigest()

        # List schema
        manifest_list = _write_file(
            self.tmp / "manifest-ok" / "rollback.json",
            json.dumps(
                {
                    "schema_version": 1,
                    "files": [
                        {"backup_path": "bk/settings.bak", "sha256": h1},
                        {"backup_path": str(b2), "sha256": h2.upper()},
                    ],
                }
            ),
        )
        report, code = doctor.run_doctor(home=home, install_dir=install_dir, manifest=manifest_list)
        self.assertEqual(code, 0)
        self.assertEqual(report["checks"]["manifest"]["status"], "pass")
        self.assertEqual(report["checks"]["manifest"]["verified_count"], 2)

        # Dict schema
        manifest_dict = _write_file(
            self.tmp / "manifest-ok" / "rollback_dict.json",
            json.dumps(
                {
                    "files": {
                        "bk/settings.bak": h1,
                        "bk/claude.bak": {"sha256": h2},
                    }
                }
            ),
        )
        report_d, code_d = doctor.run_doctor(
            home=home, install_dir=install_dir, manifest=manifest_dict
        )
        self.assertEqual(code_d, 0)
        self.assertEqual(report_d["checks"]["manifest"]["status"], "pass")

        # Tampered backup file -> sha256_mismatch
        b1.write_bytes(b"tampered")
        report_bad, code_bad = doctor.run_doctor(
            home=home, install_dir=install_dir, manifest=manifest_list
        )
        self.assertEqual(code_bad, 1)
        self.assertEqual(report_bad["checks"]["manifest"]["status"], "fail")
        reasons = {e["path"]: e["reason"] for e in report_bad["checks"]["manifest"]["entries"]}
        self.assertEqual(reasons["bk/settings.bak"], "sha256_mismatch")

        # Missing backup file
        b1.unlink()
        report_miss, code_miss = doctor.run_doctor(
            home=home, install_dir=install_dir, manifest=manifest_list
        )
        self.assertEqual(code_miss, 1)
        reasons_m = {e["path"]: e["reason"] for e in report_miss["checks"]["manifest"]["entries"]}
        self.assertEqual(reasons_m["bk/settings.bak"], "missing_backup_file")

        # Invalid schema (bad hex)
        bad_schema = _write_file(
            self.tmp / "manifest-ok" / "bad_schema.json",
            json.dumps({"files": [{"backup_path": "bk/claude.bak", "sha256": "not-hex"}]}),
        )
        report_s, code_s = doctor.run_doctor(home=home, install_dir=install_dir, manifest=bad_schema)
        self.assertEqual(code_s, 1)
        self.assertIn("invalid_schema", report_s["checks"]["manifest"]["reason"])

        # Missing manifest file
        report_nf, code_nf = doctor.run_doctor(
            home=home, install_dir=install_dir, manifest=self.tmp / "no-such-manifest.json"
        )
        self.assertEqual(code_nf, 1)
        self.assertEqual(report_nf["checks"]["manifest"]["reason"], "missing")

    def test_daemon_probe_loopback_pass_and_fail(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "probe-ok")
        with _ReadyServer(200, READY_OK_BODY) as srv:
            # Passing URL directly to --probe-daemon
            code, out, err = _run_cli(
                [
                    "--home",
                    str(home),
                    "--install-dir",
                    str(install_dir),
                    "--probe-daemon",
                    srv.url,
                    "--json",
                ]
            )
            self.assertEqual(code, 0, out + err)
            data = json.loads(out)
            self.assertEqual(data["checks"]["daemon_probe"]["status"], "pass")
            self.assertEqual(data["checks"]["daemon_probe"]["http_status"], 200)
            self.assertEqual(srv.paths_seen, ["/v1/ready"])

            # Passing --probe-daemon with --daemon-url
            code2, out2, _ = _run_cli(
                [
                    "--home",
                    str(home),
                    "--install-dir",
                    str(install_dir),
                    "--daemon-url",
                    srv.url,
                    "--probe-daemon",
                    "--json",
                ]
            )
            self.assertEqual(code2, 0)
            self.assertEqual(json.loads(out2)["checks"]["daemon_probe"]["status"], "pass")

        # Non-200 response -> FAIL (exit 1)
        with _ReadyServer(503, b'{"status":"starting"}') as srv503:
            code3, out3, _ = _run_cli(
                [
                    "--home",
                    str(home),
                    "--install-dir",
                    str(install_dir),
                    "--probe-daemon",
                    srv503.url,
                    "--json",
                ]
            )
            self.assertEqual(code3, 1)
            data3 = json.loads(out3)
            self.assertEqual(data3["checks"]["daemon_probe"]["status"], "fail")
            self.assertEqual(data3["checks"]["daemon_probe"]["http_status"], 503)

    def test_daemon_probe_blocks_redirect_without_leaking_token(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "probe-redirect")
        token = "sk-ant-secret123"
        metadata_host = "169.254.169.254"
        location = f"http://{metadata_host}/latest/meta-data?token={token}"
        connect = socket.create_connection

        with _ReadyServer(302, b"", location=location) as srv:
            def connect_to_server(address, *args, **kwargs):
                self.assertEqual(address, ("127.0.0.1", srv.port))
                return connect(address, *args, **kwargs)

            with mock.patch("socket.create_connection", side_effect=connect_to_server):
                code, out, _ = _run_cli(
                    ["--home", str(home), "--install-dir", str(install_dir),
                     "--probe-daemon", srv.url, "--json"]
                )

            self.assertEqual(srv.paths_seen, ["/v1/ready"])

        self.assertNotIn(token, out)
        self.assertEqual(code, 1)
        probe = json.loads(out)["checks"]["daemon_probe"]
        self.assertEqual(probe["status"], "fail")
        self.assertEqual(probe["http_status"], 302)

    def _probe(self, status_code: int, body: bytes) -> dict:
        with _ReadyServer(status_code, body) as srv:
            return doctor.check_daemon_probe(srv.url, timeout_s=doctor.MAX_DAEMON_TIMEOUT_S)

    def test_readiness_supported_ready_true_passes(self) -> None:
        probe = self._probe(200, READY_OK_BODY)
        self.assertEqual(probe["status"], "pass")
        self.assertIsNone(probe["reason"])
        self.assertNotIn("failure_kind", probe)

    def test_readiness_bad_payloads_fail_as_payload_errors(self) -> None:
        over = json.dumps(
            {"schema_version": 1, "ready": True, "pad": "x" * doctor.MAX_PROBE_BODY_BYTES}
        ).encode("utf-8")
        cases = {
            "html": (b"<html><body>ok</body></html>", "readiness_body_not_json"),
            "ready_false": (b'{"schema_version":1,"ready":false}', "readiness_not_ready"),
            "ready_truthy_non_bool": (b'{"schema_version":1,"ready":1}', "readiness_not_ready"),
            "ready_missing": (b'{"schema_version":1}', "readiness_not_ready"),
            "schema_unsupported": (b'{"schema_version":2,"ready":true}', "readiness_schema_version_unsupported"),
            "schema_missing": (b'{"ready":true}', "readiness_schema_version_unsupported"),
            "schema_bool": (b'{"schema_version":true,"ready":true}', "readiness_schema_version_unsupported"),
            "schema_string": (b'{"schema_version":"1","ready":true}', "readiness_schema_version_unsupported"),
            "malformed": (b'{"schema_version":1,"ready":tru', "readiness_body_not_json"),
            "duplicate_key": (b'{"schema_version":1,"ready":false,"ready":true}', "readiness_body_not_json"),
            "nan_constant": (b'{"schema_version":NaN,"ready":true}', "readiness_body_not_json"),
            "not_object": (b"[true]", "readiness_body_not_object"),
            "not_utf8": (b'{"schema_version":1,"ready":true,"x":"\xff"}', "readiness_body_not_utf8"),
            "oversized": (over, "readiness_body_too_large"),
        }
        for name, (body, reason) in cases.items():
            with self.subTest(case=name):
                probe = self._probe(200, body)
                self.assertEqual(probe["status"], "fail")
                self.assertEqual(probe["http_status"], 200)
                self.assertEqual(probe["failure_kind"], doctor.PROBE_FAILURE_READINESS_PAYLOAD)
                self.assertTrue(probe["reason"].startswith(reason), probe["reason"])
                self.assertLessEqual(len(probe["body_excerpt"]), doctor.PROBE_EXCERPT_CHARS)

    def test_readiness_body_exactly_at_ceiling_is_not_oversized(self) -> None:
        prefix = b'{"schema_version":1,"ready":true,"pad":"'
        suffix = b'"}'
        body = prefix + b"x" * (doctor.MAX_PROBE_BODY_BYTES - len(prefix) - len(suffix)) + suffix
        self.assertEqual(len(body), doctor.MAX_PROBE_BODY_BYTES)
        self.assertEqual(self._probe(200, body)["status"], "pass")

    def test_readiness_http_401_and_503_stay_http_status_failures(self) -> None:
        for code, body in (
            (401, b'{"schema_version":1,"error":{"code":"unauthorized"}}'),
            (503, b'{"schema_version":1,"ready":false,"ready_reason":"stale"}'),
            (503, b'{"schema_version":1,"ready":true}'),
        ):
            with self.subTest(code=code, body=body):
                probe = self._probe(code, body)
                self.assertEqual(probe["status"], "fail")
                self.assertEqual(probe["http_status"], code)
                self.assertEqual(probe["failure_kind"], doctor.PROBE_FAILURE_HTTP_STATUS)
                self.assertEqual(probe["reason"], f"http_error_{code}")

    def test_readiness_payload_failure_visible_in_cli_and_excerpt_redacted(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "probe-payload")
        secret = "sk-ant-payloadsecret123"
        body = f"<html>Bearer {secret}</html>".encode("utf-8")
        with _ReadyServer(200, body) as srv:
            code, out, _ = _run_cli(
                ["--home", str(home), "--install-dir", str(install_dir),
                 "--probe-daemon", srv.url, "--json"]
            )
            _, human, _ = _run_cli(
                ["--home", str(home), "--install-dir", str(install_dir),
                 "--probe-daemon", srv.url]
            )
        self.assertEqual(code, 1)
        probe = json.loads(out)["checks"]["daemon_probe"]
        self.assertEqual(probe["failure_kind"], doctor.PROBE_FAILURE_READINESS_PAYLOAD)
        self.assertEqual(probe["reason"], "readiness_body_not_json")
        self.assertNotIn(secret, out)
        self.assertNotIn(secret, human)
        self.assertIn("readiness_body_not_json", human)

    def test_loopback_only_enforcement_rejects_non_loopback_with_exit_2(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "loopback")
        for ok_url in (
            "http://127.0.0.1:8787",
            "http://localhost:8787/ignored",
            "https://[::1]:8787",
        ):
            self.assertTrue(doctor.validate_loopback_daemon_url(ok_url).endswith("/v1/ready"))

        bad_urls = (
            "https://example.com:8787",
            "http://203.0.113.8:8787",
            "http://198.51.100.1:8787",
            "http://0.0.0.0:8787",
            "http://127.0.0.2:8787",
            "file:///etc/hosts",
            "http://user:pass@127.0.0.1:8787",
            "http://127.0.0.1:0",
        )
        for bad in bad_urls:
            with self.subTest(url=bad):
                code, out, _ = _run_cli(
                    [
                        "--home",
                        str(home),
                        "--install-dir",
                        str(install_dir),
                        "--probe-daemon",
                        bad,
                        "--json",
                    ]
                )
                self.assertEqual(code, 2, f"expected exit 2 for {bad}, got {code}: {out}")
                self.assertEqual(json.loads(out)["overall"], "error")

        # Invalid timeout (> 2.0 or <= 0)
        for bad_timeout in ("0", "-1", "2.5"):
            code, _, _ = _run_cli(
                [
                    "--home",
                    str(home),
                    "--install-dir",
                    str(install_dir),
                    "--probe-daemon",
                    "http://127.0.0.1:8787",
                    "--daemon-timeout",
                    bad_timeout,
                    "--json",
                ]
            )
            self.assertEqual(code, 2)

    def test_home_paths_in_report_strings(self) -> None:
        person = "Example O'Person"
        for prefix, sep in (
            (rf"C:\Users\{person}", "\\"),
            ("d:/USERS/example-user", "/"),
            ("/home/example-user", "/"),
            (f"/Users/{person}", "/"),
        ):
            with self.subTest(prefix=prefix):
                path = prefix + sep + "hook.py"
                display = "~" + sep + "hook.py"
                command = f'python "{path}" --home "{prefix}" --verbose'
                report = {"path": path, "entries": [{"command": command, "reason": f"missing: {json.dumps(path)}"}]}
                cleaned = doctor.redact_obj(report)
                self.assertEqual(cleaned["path"], display)
                entry = cleaned["entries"][0]
                self.assertEqual(entry["command"], f'python "{display}" --home "~" --verbose')
                self.assertEqual(entry["reason"], f"missing: {json.dumps(display)}")

    def test_home_boundaries_preserve_urls_commands_and_delimiters(self) -> None:
        linux_home = "/home/example"
        mac_home = "/Users/example"
        for value in (
            "/opt/bin/fw-mcp", "https://example.org/home/index", "src/Users/example",
            "https://users/example/profile", "path:/users/example", r"dir:\users\example",
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value), value)
        for value, expected in (
            ("file:///C:/Users/example/file", "file:///~/file"),
            ("file:///home/example/report.txt", "file://~/report.txt"),
            ("file:///Users/example/report.txt", "file://~/report.txt"),
            ("file:/users/example", "file:~"),
            (r"\\?\C:\Users\example\file", r"\\?\~\file"),
            ("/users/example/file", "~/file"),
            ("/UsErS/example/file", "~/file"),
            ("/mnt/c/Users/example/file", "~/file"),
            ("error on '/home/example': failed", "error on '~': failed"),
            ("{'path': '/home/example'}", "{'path': '~'}"),
            (r"PATH=C:\Users\example;C:\Windows\System32", r"PATH=~;C:\Windows\System32"),
            ("PATH=/home/example:/usr/bin", "PATH=~:/usr/bin"),
            ("PATH=bin:/home/example/bin", "PATH=bin:~/bin"),
            ("PATH=bin:/Users/example/bin", "PATH=bin:~/bin"),
            ("bin:/users/example/bin", "bin:~/bin"),
            ("PATH=/home/example:/Users/example/bin", "PATH=~:~/bin"),
            (f"python {linux_home} script.py", "python ~ script.py"),
            (f"python {linux_home} scripts/check.py --flag", "python ~ scripts/check.py --flag"),
            (f"error in {linux_home} reading .claude/settings.json", "error in ~ reading .claude/settings.json"),
            (f'python {linux_home} env="prod"', 'python ~ env="prod"'),
            (f"{linux_home}=home", "~=home"),
            (f"python {mac_home} scripts/check.py", "python ~ scripts/check.py"),
            ("(/home/example), [/Users/example]", "(~), [~]"),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value), expected)

    def test_configured_home_boundaries(self) -> None:
        mac_home = PurePosixPath("/Users") / "Example Person"
        wsl_home = PurePosixPath("/mnt/c/Users") / "Example Person"
        for home, value, expected in (
            (PureWindowsPath(r"\\server\Example$"), r"\\SERVER\example$\bin", r"~\bin"),
            (PureWindowsPath(r"\\server\Example$"), r"\\server\Example$", "~"),
            (PureWindowsPath(r"D:\Profiles\Example"), r"PATH=D:\Profiles\example;C:\Windows", r"PATH=~;C:\Windows"),
            (PureWindowsPath(r"D:\Profiles\Example"), r"error (D:\Profiles\example)", "error (~)"),
            (mac_home, str(mac_home).lower(), "~"),
            (wsl_home, str(wsl_home).upper(), "~"),
            (PurePosixPath("/srv/work/me"), "file:///srv/work/me/file", "file://~/file"),
            (PurePosixPath("profiles/example"), "python ./profiles/example/hook.py", "python ~/hook.py"),
            (PureWindowsPath("profiles/example"), r"python .\profiles\example\hook.py", r"python ~\hook.py"),
            (PurePosixPath("/Users/example"), "path:/users/example", "path:/users/example"),
            (PurePosixPath("/Users/example"), r"dir:\users\example", r"dir:\users\example"),
            (PurePosixPath("pass"), "pass", "pass"),
            (PurePosixPath("pass"), "pass/bin", "~/bin"),
            (PurePosixPath("/srv/work/me"), "/srv/work/me2/file", "/srv/work/me2/file"),
            (PurePosixPath("/srv/work/me"), "/srv/work/me=value", "~=value"),
            (PurePosixPath("/users/example"), "bin:/users/example", "bin:~"),
            (PurePosixPath("/srv/work/me"), "https://example.org//srv/work/me/index",
             "https://example.org//srv/work/me/index"),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value, homes=doctor.home_pattern(home)), expected)

    def test_localhost_file_urls_and_unc_share_aliases(self) -> None:
        for prefix in ("/home/example", "/Users/example"):
            value = f"file://localhost{prefix}/report.txt"
            self.assertEqual(doctor.redact_obj(value), "file://localhost/~/report.txt")
        custom = doctor.home_pattern(PurePosixPath("/srv/profile"))
        self.assertEqual(doctor.redact_obj("file://LOCALHOST/srv/profile/report", homes=custom),
                         "file://LOCALHOST/~/report")
        unc = doctor.home_pattern(PureWindowsPath(r"\\server\Example$"))
        for value, expected in (
            (r"\\?\UNC\server\Example$\bin", r"~\bin"),
            (r"\\\\?\\UNC\\SERVER\\example$\\bin", r"~\\bin"),
            ("file://server/Example$/bin", "file://~/bin"),
            ("file://server/Example%24/bin", "file://~/bin"),
            ("file://%3F/UNC/server/Example%24/bin", "file://~/bin"),
            ("https://server/Example$/bin", "https://server/Example$/bin"),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value, homes=unc), expected)
        nested = doctor.home_pattern(PureWindowsPath(r"\\server\staff\Example Person"))
        self.assertEqual(doctor.redact_obj("file://server/staff/Example%20Person/bin", homes=nested), "file://~/bin")

    def test_encoded_configured_homes_and_uri_boundaries(self) -> None:
        posix = PurePosixPath("/srv/Example Person")
        unc = PureWindowsPath(r"\\server\Example$")
        for home, value, expected in (
            (posix, "file://localhost/srv/Example%20Person/report.txt", "file://localhost/~/report.txt"),
            (posix, "file:///srv/Example%20Person?view=1", "file://~?view=1"),
            (PureWindowsPath(r"D:\Profiles\Example Person"), "file:///D:/Profiles/Example%20Person#log",
             "file:///~#log"),
            (unc, "file://server/Example$?view=1", "file://~?view=1"),
            (unc, "file://server/Example%24#log", "file://~#log"),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value, homes=doctor.home_pattern(home)), expected)

    def test_mixed_uri_encoding_preserves_posix_path_case(self) -> None:
        unc = doctor.home_pattern(PureWindowsPath(r"\\server\Example Person$"))
        for share in ("Example%20Person$", "Example Person%24", "%45xample%20Person$"):
            with self.subTest(share=share):
                uri = f"file://server/{share}/report.txt"
                self.assertEqual(doctor.redact_obj(uri, homes=unc), "file://~/report.txt")
        homes = doctor.home_pattern(PurePosixPath("/srv/Example Person+é"))
        for name in ("Example%20Person+%c3%A9", "Example Person%2bé", "%45xample%20Person%2B%C3%a9"):
            with self.subTest(name=name):
                uri = f"file://localhost/srv/{name}/log"
                self.assertEqual(doctor.redact_obj(uri, homes=homes), "file://localhost/~/log")
        for name in ("example%20Person+é", "%65xample%20Person+é"):
            uri = f"file:///srv/{name}/log"
            self.assertEqual(doctor.redact_obj(uri, homes=homes), uri)

    def test_shell_escaped_home_and_redirection(self) -> None:
        homes = doctor.home_pattern(PurePosixPath("/srv/Example Person"))
        for path in (r"/srv/Example\ Person", r"/srv/Example\\ Person", "/srv/Example%20Person"):
            with self.subTest(path=path):
                command = f"python {path}/hook.py {path}>report.txt"
                self.assertEqual(doctor.redact_obj(command, homes=homes), "python ~/hook.py ~>report.txt")

    def test_shell_escaped_profile_punctuation_in_commands_and_json(self) -> None:
        for punctuation in string.punctuation.replace("/", "") + " ":
            with self.subTest(punctuation=punctuation):
                homes = doctor.home_pattern(PurePosixPath(f"/srv/Example{punctuation}Other"))
                command = f"python /srv/Example\\{punctuation}Other/hook.py"
                expected = "python ~/hook.py"
                self.assertEqual(doctor.redact_obj(command, homes=homes), expected)
                self.assertEqual(doctor.redact_obj(json.dumps(command), homes=homes), json.dumps(expected))

    def test_empty_unc_root_leaves_normal_text_alone(self) -> None:
        for root in (PureWindowsPath(r"\\"), PureWindowsPath("//?/UNC/")):
            with self.subTest(root=root):
                homes = doctor.home_pattern(root)
                self.assertEqual(doctor.redact_obj(["", "pass", "/home/example/bin"], homes=homes),
                                 ["", "pass", "~/bin"])

    def test_quoted_homes_and_prose(self) -> None:
        mac = "/Users/example"
        linux = "/home/example"
        windows = r"C:\Users\example"
        for value, expected in (
            (f'"{linux} Smith/hook.py"', '"~/hook.py"'),
            (f"'{mac} Smith'", "'~'"),
            (f'"{windows} O\'Person"', '"~"'),
            (f"{mac} failed reading .claude/settings.json", "~ failed reading .claude/settings.json"),
            (f"{mac} can't read settings.json", "~ can't read settings.json"),
            (f"{windows} O'Person", "~"),
            (f"{mac} can't", "~ can't"),
            (f"{windows} O'Person\\bin", r"~\bin"),
            (f'"{mac} can\'t read settings.json', '"~ can\'t read settings.json'),
        ):
            with self.subTest(value=value):
                self.assertEqual(doctor.redact_obj(value), expected)
        for home in (PurePosixPath(linux), PurePosixPath(mac), PureWindowsPath(windows)):
            with self.subTest(home=home):
                value = f'python "{home} Smith/hook.py"'
                self.assertEqual(doctor.redact_obj(value, homes=doctor.home_pattern(home)), 'python "~/hook.py"')
        known = doctor.home_pattern(PureWindowsPath(windows + " O'Person"))
        self.assertEqual(doctor.redact_obj(windows + " O'Person", homes=known), "~")
        shorter = doctor.home_pattern(PureWindowsPath(windows))
        self.assertEqual(doctor.redact_obj(windows + " O'Person", homes=shorter), "~")
        self.assertEqual(doctor.redact_obj(windows + r" O'Person\bin", homes=shorter), r"~\bin")

    def test_quoted_profile_component_extends_configured_home(self) -> None:
        prefix = r"C:\Users\example"
        homes = doctor.home_pattern(PureWindowsPath(prefix))
        for quote in ("'", '"'):
            for suffix in ("&Other", " & Other", " & other", "&other&team", "&Other (Work)", ", Jr.",
                           " (Work), O'Person", ";Team+Lab", " & Other (Work), Team"):
                with self.subTest(quote=quote, suffix=suffix):
                    command = f"python {quote}{prefix}{suffix}\\hook.py{quote}"
                    expected = f"python {quote}~\\hook.py{quote}"
                    self.assertEqual(doctor.redact_obj(command, homes=homes), expected)
                    self.assertEqual(doctor.redact_obj(command), expected)
        self.assertEqual(doctor.redact_obj(prefix + r"&C:\Windows\bin", homes=homes), r"~&C:\Windows\bin")
        command = f"""python "{prefix} & 'Co' (Work)\\hook.py" --verbose"""
        self.assertEqual(doctor.redact_obj(command, homes=homes), 'python "~\\hook.py" --verbose')

    def test_bare_executable_masks_complete_profile_component(self) -> None:
        prefix = r"C:\Users\example"
        homes = doctor.home_pattern(PureWindowsPath(prefix))
        for suffix in ("&Other", "&Other (Work)", ", Other", " (Lab), O'Person"):
            with self.subTest(suffix=suffix):
                path = prefix + suffix + r"\fw-mcp.exe"
                self.assertEqual(doctor.redact_obj(path, homes=homes), r"~\fw-mcp.exe")
                self.assertEqual(doctor.redact_obj({"path": path}), {"path": r"~\fw-mcp.exe"})
        nested = prefix + r"&Other (Work)\Work & Dev\fw-mcp.exe"
        self.assertEqual(doctor.redact_obj(nested, homes=homes), r"~\Work & Dev\fw-mcp.exe")
        self.assertEqual(doctor.redact_obj("/Users/example&other/bin/fw-mcp", homes=homes), "~/bin/fw-mcp")

    def test_profile_names_do_not_consume_diagnostic_prose(self) -> None:
        mac = "/Users/example"
        homes = doctor.home_pattern(PurePosixPath(mac))
        for message in ("failed reading config/settings.json", "can't read settings.json"):
            for quote in ("", '"', "'"):
                with self.subTest(message=message, quote=quote):
                    text = f"{quote}{mac} {message}{quote}"
                    expected = f"{quote}~ {message}{quote}"
                    self.assertEqual(doctor.redact_obj(text), expected)
                    self.assertEqual(doctor.redact_obj(text, homes=homes), expected)
        self.assertEqual(doctor.redact_obj(f"{mac} scripts/check.py", homes=homes), "~ scripts/check.py")
        other = doctor.home_pattern(PurePosixPath("/srv/other"))
        self.assertEqual(doctor.redact_obj(f"{mac} scripts/check.py", homes=other), "~ scripts/check.py")
        self.assertEqual(doctor.redact_obj(f'"{mac} Mary Smith/hook.py"'), '"~/hook.py"')

    def test_web_urls_preserve_paths_but_still_mask_secrets(self) -> None:
        homes = doctor.home_pattern(PurePosixPath("/srv/profile"))
        for url in ("https://example.org/?next=/users/example/profile", "http://[::1]/home/example",
                    "https://example.org/?next=/srv/profile/bin", "https://example.org/C:/Users/example/bin"):
            with self.subTest(url=url):
                text = f'"{url}" /home/example/hook.py'
                self.assertEqual(doctor.redact_obj(text, homes=homes), f'"{url}" ~/hook.py')
        url = "https://example.org/?next=/Users/example/file&token="
        self.assertEqual(doctor.redact_obj(url + "fixture-secret"), url + doctor.REDACTED)

    def test_web_url_ends_before_pipeline_and_preserves_internal_apostrophes(self) -> None:
        for url in ("https://example.org/feed", "https://example.org/O'Neil?next=/users/example/profile"):
            for quote in ("", '"', "'"):
                with self.subTest(url=url, quote=quote):
                    command = f"python fetch.py {quote}{url}{quote}"
                    self.assertEqual(doctor.redact_obj(command + "|/home/example/bin/filter"),
                                     command + "|~/bin/filter")

    def test_web_url_operators_only_end_unquoted_urls(self) -> None:
        url = "https://example.org/feed?item=1&next=/users/example/profile"
        path = "/home/example/bin/filter"
        for op in ("&&", ";", ">", "<", "|"):
            with self.subTest(op=op):
                self.assertEqual(doctor.redact_obj(url + op + path), url + op + "~/bin/filter")
                for quote in ("'", '"'):
                    quoted = f"{quote}{url}{op}{path}{quote}"
                    self.assertEqual(doctor.redact_obj(quoted + op + path), quoted + op + "~/bin/filter")

    def test_single_ampersand_outside_query_ends_unquoted_url(self) -> None:
        homes = doctor.home_pattern(PurePosixPath("/srv/example"))
        feed = "https://example.org/feed"
        query = "https://example.org/?a=1&next=/users/example/profile"
        self.assertEqual(doctor.redact_obj(query, homes=homes), query)
        for url in (feed, query, query + "#section", f'"{feed}&/users/example/profile"'):
            with self.subTest(url=url):
                command = f"python fetch.py {url}&/srv/example/bin/filter"
                expected = f"python fetch.py {url}&~/bin/filter"
                self.assertEqual(doctor.redact_obj(command, homes=homes), expected)

    def test_custom_pattern_without_scheme_group(self) -> None:
        self.assertEqual(doctor.redact_obj("/custom/bin", homes=re.compile("/custom")), "~/bin")

    def test_relative_home_in_cli_json(self) -> None:
        home = Path("profiles") / "example-user"
        code, out, err = _run_cli(["--home", home.as_posix(), "--json"])
        self.assertEqual((code, err), (1, ""))
        self.assertNotIn("example-user", out)
        self.assertEqual(json.loads(out)["checks"]["claude_mcp"]["path"], str(Path("~") / ".claude.json"))

    def test_config_error_and_human_summary_mask_paths(self) -> None:
        home = self.tmp / "custom profile"
        problem = f"invalid profile ({home})"
        with mock.patch.object(doctor, "run_doctor", side_effect=doctor.ConfigError(problem)):
            code, out, err = _run_cli(["--home", str(home), "--json"])
            self.assertEqual((code, err), (2, ""))
            self.assertEqual(json.loads(out)["error"], "invalid profile (~)")
            self.assertEqual(_run_cli(["--home", str(home)]), (2, "", "error: invalid profile (~)\n"))
        manifest = _write_file(self.tmp / "rollback.json", json.dumps({"files": {str(home / "backup"): "bad"}}))
        code, out, err = _run_cli(["--home", str(home), "--manifest", str(manifest)])
        self.assertEqual((code, err), (1, ""))
        self.assertIn(repr(str(Path("~") / "backup")), out)
        self.assertNotIn("custom profile", out)

    def test_json_hides_configured_home_unless_local_paths_requested(self) -> None:
        home = self.tmp / "custom profile"
        install = home / ".fleet-watch" / "bin"
        for name in doctor.REQUIRED_BINARIES:
            _write_file(install / name, b"fixture").chmod(0o755)
        hook = f'python "{home / "hook.py"}" api_key=fixture-secret'
        _write_file(home / ".claude" / "settings.json", json.dumps({"hooks": {"Stop": [{"command": hook}]}}))
        manifest = home / "rollback.json"
        args = ["--json", "--home", str(home), "--manifest", str(manifest)]
        for local in (False, True):
            with self.subTest(local=local):
                code, out, err = _run_cli(args + (["--show-local-paths"] if local else []))
                self.assertEqual((code, err), (1, ""))
                self.assertNotIn("fixture-secret", out)
                self.assertEqual("custom profile" in out, local)
                root = home if local else Path("~")
                checks = json.loads(out)["checks"]
                bins = checks["binaries"]
                expected_install = root / ".fleet-watch" / "bin"
                self.assertEqual(bins["install_dir"], str(expected_install))
                self.assertEqual(bins["binaries"]["fw-mcp"]["path"], str(expected_install / "fw-mcp"))
                self.assertEqual(checks["claude_hooks"]["path"], str(root / ".claude" / "settings.json"))
                command = checks["claude_hooks"]["legacy_python_hooks"][0]["command"]
                self.assertIn(f'python "{root / "hook.py"}"', command)
                self.assertIn(doctor.REDACTED, command)
                self.assertEqual(checks["claude_mcp"]["path"], str(root / ".claude.json"))
                self.assertEqual(checks["manifest"]["path"], str(root / manifest.name))

    def test_secret_redaction_never_leaks_tokens_or_authorization_or_api_key(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "redact")
        bearer_val = "tok_" + "A1b2C3d4E5f6G7h8"
        api_key_val = "key_" + "Z9y8X7w6V5u4T3s2"
        auth_val = "hdr_" + "M1n2O3p4Q5r6S7t8"

        # Put secrets in a legacy python hook command and in daemon /v1/ready body
        _write_file(
            home / ".claude" / "settings.json",
            json.dumps(
                {
                    "hooks": {
                        "PreToolUse": [
                            {
                                "hooks": [
                                    {"type": "command", "command": "fw-hook-shim pre"},
                                    {
                                        "type": "command",
                                        "command": (
                                            f"python3 hook.py --header 'Authorization: Bearer {bearer_val}' "
                                            f"api_key={api_key_val}"
                                        ),
                                    },
                                ]
                            }
                        ]
                    }
                }
            ),
        )

        body = json.dumps(
            {
                "ready": True,
                "Authorization": f"Bearer {auth_val}",
                "api_key": api_key_val,
            }
        ).encode("utf-8")

        with _ReadyServer(200, body) as srv:
            code, out_json, _ = _run_cli(
                [
                    "--home",
                    str(home),
                    "--install-dir",
                    str(install_dir),
                    "--probe-daemon",
                    srv.url,
                    "--json",
                ]
            )
            self.assertEqual(code, 1)
            for secret in (bearer_val, api_key_val, auth_val):
                self.assertNotIn(secret, out_json)
            self.assertIn(doctor.REDACTED, out_json)

        # Direct redact_obj check for Authorization / api_key keys
        sanitized = doctor.redact_obj(
            {
                "Authorization": f"Bearer {auth_val}",
                "api_key": api_key_val,
                "nested": {"X-Api-Key": api_key_val, "safe": "ok"},
            }
        )
        self.assertEqual(sanitized["Authorization"], doctor.REDACTED)
        self.assertEqual(sanitized["api_key"], doctor.REDACTED)
        self.assertEqual(sanitized["nested"]["X-Api-Key"], doctor.REDACTED)
        self.assertEqual(sanitized["nested"]["safe"], "ok")


if __name__ == "__main__":
    unittest.main()
