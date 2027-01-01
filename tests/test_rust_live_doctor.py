"""Unit tests for tools/rust_live_doctor.py.

    python -I -X utf8 -m unittest tests/test_rust_live_doctor.py
"""

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
import errno
import hashlib
import io
import json
import os
from pathlib import Path, PureWindowsPath
import select
import shutil
import socket
import ssl
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

sys.dont_write_bytecode = True

if __package__:
    from .support.doctor_ready_server import READY_OK_BODY, _ReadyServer
else:
    from support.doctor_ready_server import READY_OK_BODY, _ReadyServer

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
                            "command": f'"{install_dir / ("fw-hook-shim" + suffix)}" pre-tool',
                        }
                    ],
                }
            ],
            "Stop": [
                {
                    "hooks": [
                        {
                            "type": "command",
                            "command": f'"{install_dir / ("fw-hook-shim" + suffix)}" stop',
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

    def test_only_a_well_formed_shim_executable_counts_as_rust(self) -> None:
        shim = r"C:\Program Files\Orbis\fw-hook-shim.exe"
        for command, rust, python in (
            ('fw-hook-shim --module "usage_hook', 0, 0),
            ('"fw-hook-shim --module usage_hook', 0, 0),
            ('fw-hook-shim --module="usage_hook', 0, 0),
            (f"{shim} --module usage_hook", 0, 0),
            ('python.exe hook.py "fw-hook-shim.exe"', 0, 1),
            ("FW_SHIM=/opt/fw-hook-shim python3 /opt/usage_hook.py", 0, 1),
            ("FW_SHIM=/opt/fw-hook-shim CUSTOM=1 python3 -m usage_hook", 0, 1),
            (f'CUSTOM="env value" MODE=on "{shim}" --module usage_hook', 1, 0),
            ('echo fw-hook-shim', 0, 0),
            (f'"{shim}" --module usage_hook', 1, 0),
        ):
            with self.subTest(command=command):
                entry = {"type": "command", "command": command}
                _write_file(self.tmp / ".claude" / "settings.json",
                            json.dumps({"hooks": {"UserPromptSubmit": [{"hooks": [entry]}]}}))
                check = doctor.check_claude_hooks(self.tmp)
                self.assertEqual(check["rust_hook_count"], rust)
                self.assertEqual(check["legacy_python_hook_count"], python)
                self.assertEqual(check["status"], "pass" if rust else "fail")

    def test_malformed_registration_cannot_hide_beside_a_valid_shim(self) -> None:
        for broken in ('python3 "/opt/usage_hook.py', 'fw-hook-shim --module "usage_hook'):
            with self.subTest(broken=broken):
                entries = [{"command": "fw-hook-shim --module usage_hook"}, {"command": broken}]
                _write_file(self.tmp / ".claude" / "settings.json",
                            json.dumps({"hooks": {"UserPromptSubmit": [{"hooks": entries}]}}))
                check = doctor.check_claude_hooks(self.tmp)
                self.assertEqual(check["total_hook_count"], 2)
                self.assertEqual(check["rust_hook_count"], 1)
                self.assertEqual(check["status"], "fail")
                self.assertEqual(check["reason"], "malformed_hook_command")

    def test_invalid_command_entries_fail_with_a_valid_shim_in_either_layout(self) -> None:
        valid = {"type": "command", "command": "fw-hook-shim --module usage_hook"}
        invalid = [{"type": "command"}] + [
            {"type": "command", "command": cmd}
            for cmd in (" \t", None, 15, [], '"" --module usage_hook', "''", '" "')
        ]
        for entry in invalid:
            for groups in ([valid, entry], [{"hooks": [valid, entry]}]):
                with self.subTest(groups=groups):
                    _write_file(self.tmp / ".claude" / "settings.json",
                                json.dumps({"hooks": {"UserPromptSubmit": groups}}))
                    check = doctor.check_claude_hooks(self.tmp)
                    self.assertEqual(check["status"], "fail")
                    self.assertEqual(check["reason"], "malformed_hook_command")
                    self.assertEqual(check["total_hook_count"], 2)
                    self.assertEqual(check["rust_hook_count"], 1)

    def test_non_command_hooks_are_ignored(self) -> None:
        entries = [{"command": "fw-hook-shim --module usage_hook"},
                   {"type": "prompt", "prompt": "check this", "command": None},
                   {"type": "http", "url": "https://example.org", "command": "python hook.py"}]
        _write_file(self.tmp / ".claude" / "settings.json",
                    json.dumps({"hooks": {"UserPromptSubmit": [{"hooks": entries}]}}))
        check = doctor.check_claude_hooks(self.tmp)
        self.assertEqual(check["status"], "pass")
        self.assertEqual(check["total_hook_count"], 1)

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
        base = ["--home", str(home), "--install-dir", str(install_dir)]
        with _ReadyServer(200, READY_OK_BODY) as srv:
            # Passing URL directly to --probe-daemon
            code, out, err = _run_cli([*base, "--probe-daemon", srv.url, "--json"])
            self.assertEqual(code, 0, out + err)
            data = json.loads(out)
            self.assertEqual(data["checks"]["daemon_probe"]["status"], "pass")
            self.assertEqual(data["checks"]["daemon_probe"]["http_status"], 200)
            self.assertEqual(srv.paths_seen, ["/v1/ready"])

            # Passing --probe-daemon with --daemon-url
            code2, out2, _ = _run_cli([*base, "--daemon-url", srv.url, "--probe-daemon", "--json"])
            self.assertEqual(code2, 0)
            self.assertEqual(json.loads(out2)["checks"]["daemon_probe"]["status"], "pass")

            # Bare --probe-daemon without local-api.json exits 2 cleanly
            code_missing, out_missing, _ = _run_cli([*base, "--probe-daemon", "--json"])
            self.assertEqual(code_missing, 2)
            self.assertIn("local-api.json", json.loads(out_missing)["error"])

            # Bare --probe-daemon resolves http_port from ~/.fleet-watch/daemon/local-api.json
            _write_file(
                home / ".fleet-watch" / "daemon" / "local-api.json",
                json.dumps({"port": 1, "http_port": srv.port, "token": "t" * 32, "instance": "a" * 16}),
            )
            code_auto, out_auto, err_auto = _run_cli([*base, "--probe-daemon", "--json"])
            self.assertEqual(code_auto, 0, out_auto + err_auto)
            auto_probe = json.loads(out_auto)["checks"]["daemon_probe"]
            self.assertEqual(auto_probe["status"], "pass")
            self.assertEqual(auto_probe["url"], f"http://127.0.0.1:{srv.port}/v1/ready")

            # Missing http_port must NOT fall back to binary IPC `port`
            _write_file(
                home / ".fleet-watch" / "daemon" / "local-api.json",
                json.dumps({"port": srv.port, "token": "t" * 32, "instance": "a" * 16}),
            )
            code_no_http, out_no_http, _ = _run_cli([*base, "--probe-daemon", "--json"])
            self.assertEqual(code_no_http, 2)
            self.assertIn("http_port", json.loads(out_no_http)["error"])

        # Non-200 response -> FAIL (exit 1)
        with _ReadyServer(503, b'{"status":"starting"}') as srv503:
            code3, out3, _ = _run_cli([*base, "--probe-daemon", srv503.url, "--json"])
            self.assertEqual(code3, 1)
            data3 = json.loads(out3)
            self.assertEqual(data3["checks"]["daemon_probe"]["status"], "fail")
            self.assertEqual(data3["checks"]["daemon_probe"]["http_status"], 503)

    def test_daemon_probe_blocks_redirect_without_leaking_token(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "probe-redirect")
        token = "sk-ant-secret123"
        metadata_host = "169.254.169.254"
        location = f"http://{metadata_host}/latest/meta-data?token={token}"
        response = f"HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\r\n"
        sock = mock.Mock(spec=socket.socket)
        sock.makefile.return_value = io.BufferedReader(io.BytesIO(response.encode("ascii")))
        # Freeze the probe budget even if Windows deschedules the worker before connect().
        with mock.patch("time.monotonic", return_value=100.0), \
                mock.patch("socket.create_connection", return_value=sock) as connect:
            code, out, err = _run_cli(
                ["--home", str(home), "--install-dir", str(install_dir),
                 "--probe-daemon", "http://127.0.0.1:8765", "--json"]
            )

        connect.assert_called_once()
        self.assertEqual(connect.call_args.args[0], ("127.0.0.1", 8765))
        sock.sendall.assert_called_once()
        self.assertTrue(sock.sendall.call_args.args[0].startswith(b"GET /v1/ready HTTP/"))
        self.assertNotIn(token, out + err)
        self.assertNotIn(metadata_host, out + err)
        self.assertEqual(code, 1)
        probe = json.loads(out)["checks"]["daemon_probe"]
        self.assertEqual(probe["status"], "fail")
        self.assertEqual(probe["http_status"], 302)

    def _probe(self, status_code: int, body: bytes) -> dict:
        with _ReadyServer(status_code, body) as srv:
            return doctor.check_daemon_probe(srv.url, timeout_s=doctor.MAX_DAEMON_TIMEOUT_S)

    def test_truncated_chunked_response_is_a_structured_cli_failure(self) -> None:
        home, install_dir = _make_healthy_env(self.tmp / "truncated")
        with _ReadyServer(raw_response=lambda stream: stream.write(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n10\r\nshort"
        )) as srv:
            code, out, err = _run_cli(["--home", str(home), "--install-dir", str(install_dir),
                                       "--probe-daemon", srv.url, "--json"])
        self.assertEqual(code, 1, err)
        probe = json.loads(out)["checks"]["daemon_probe"]
        self.assertEqual(probe["status"], "fail")
        self.assertEqual(probe["failure_kind"], doctor.PROBE_FAILURE_CONNECTION)
        self.assertIn("IncompleteRead", probe["reason"])

    def test_valid_json_shorter_than_content_length_fails_as_incomplete(self) -> None:
        body = b'{"schema_version":1,"ready":true}'
        headers = f"HTTP/1.0 200 OK\r\nContent-Length: {len(body) + 1}\r\n\r\n".encode()
        with _ReadyServer(raw_response=lambda stream: stream.write(headers + body)) as srv:
            probe = doctor.check_daemon_probe(srv.url)
        self.assertEqual(probe["status"], "fail")
        self.assertEqual(probe["failure_kind"], doctor.PROBE_FAILURE_CONNECTION)
        self.assertIn("IncompleteRead", probe["reason"])

    def test_localhost_reaches_ipv4_only_daemon(self) -> None:
        with _ReadyServer() as srv:
            probe = doctor.check_daemon_probe(f"http://localhost:{srv.port}")
            self.assertEqual(probe["status"], "pass", probe)
            self.assertEqual(srv.paths_seen, ["/v1/ready"])

    def test_loopback_refusals_on_writable_and_exceptional_sockets(self) -> None:
        ipv6, ipv4 = mock.Mock(), mock.Mock()
        for sock in (ipv6, ipv4):
            sock.connect_ex.return_value = errno.EINPROGRESS
            sock.getsockopt.return_value = errno.ECONNREFUSED

        def refuse(readers, writers, exceptional, timeout):
            self.assertCountEqual(writers, [ipv6, ipv4])
            self.assertCountEqual(exceptional, [ipv6, ipv4])
            return [], [ipv4], [ipv6]

        with (mock.patch("socket.socket", side_effect=[ipv6, ipv4]),
              mock.patch("select.select", side_effect=refuse)):
            probe = doctor.check_daemon_probe("http://localhost:1234")
        self.assertEqual(probe["failure_kind"], doctor.PROBE_FAILURE_CONNECTION)
        for sock in (ipv6, ipv4):
            sock.getsockopt.assert_called_once_with(socket.SOL_SOCKET, socket.SO_ERROR)
            sock.close.assert_called_once()

    def test_loopback_race_and_tls_share_one_timeout(self) -> None:
        wait = select.select
        budgets = []
        handshakes = []

        def delayed_connect(readers, writers, exceptional, timeout):
            budgets.append(timeout)
            time.sleep(0.08)
            return wait(readers, writers, exceptional, timeout)

        def check_handshake(context, sock, *, server_hostname):
            handshakes.append((server_hostname, sock.gettimeout()))
            raise TimeoutError("timed out")

        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            port = listener.getsockname()[1]
            with (mock.patch("select.select", side_effect=delayed_connect),
                  mock.patch.object(ssl.SSLContext, "wrap_socket", check_handshake)):
                probe = doctor.check_daemon_probe(f"https://localhost:{port}")
        self.assertEqual(probe["failure_kind"], doctor.PROBE_FAILURE_CONNECTION)
        self.assertEqual([host for host, _ in handshakes], ["localhost"])
        self.assertLess(handshakes[0][1], budgets[0] - 0.05)

    def test_slow_headers_then_silent_body_stop_at_original_deadline(self) -> None:
        for budget, limit in ((0.3, 0.6), (2.0, 2.6)):
            done = threading.Event()

            def stall(stream):
                stream.write(b"HTTP/1.0 200 OK\r\n")
                if not done.wait(0.8 * budget):
                    stream.write(b"Content-Length: 33\r\n\r\n")
                    done.wait(budget + 1)

            with self.subTest(budget=budget), _ReadyServer(raw_response=stall) as srv:
                start = time.monotonic()
                try:
                    probe = doctor.check_daemon_probe(srv.url, timeout_s=budget)
                finally:
                    done.set()
                elapsed = time.monotonic() - start
                self.assertEqual(probe["failure_kind"], doctor.PROBE_FAILURE_CONNECTION)
                self.assertIn("timed out", probe["reason"])
                self.assertLess(elapsed, limit)

    def test_slow_drip_cannot_extend_the_overall_probe_budget(self) -> None:
        for phase in ("headers", "body"):
            def drip(stream):
                try:
                    stream.write(b"HTTP/1.0 200 OK\r\n")
                    stream.write(b"X-Slow: " if phase == "headers" else b"\r\n")
                    for _ in range(30):
                        stream.write(b" ")
                        time.sleep(0.05)
                    if phase == "headers":
                        stream.write(b"\r\n\r\n")
                    stream.write(READY_OK_BODY)
                except OSError:
                    pass  # The probe closed its connection at the deadline.

            with self.subTest(phase=phase), _ReadyServer(raw_response=drip) as srv:
                start = time.monotonic()
                probe = doctor.check_daemon_probe(srv.url, timeout_s=0.3)
                elapsed = time.monotonic() - start
                self.assertEqual(probe["status"], "fail")
                self.assertEqual(probe["failure_kind"], doctor.PROBE_FAILURE_CONNECTION)
                self.assertIn("timed out", probe["reason"])
                self.assertLess(elapsed, 1.0)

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

    def test_readiness_masks_home_before_cutting_the_excerpt(self) -> None:
        limit = doctor.PROBE_EXCERPT_CHARS
        for home, separator in (("/srv/profiles/Alice Smith", "/"), (r"D:\Profiles\Alice Smith", "\\")):
            encoded = json.dumps(home)[1:-1]
            start = '{"schema_version":1,"ready":true,"note":"Bearer abcdefghij","pad":"'
            field = '","path":"'
            padding = "x" * (limit - len(start + field + encoded) + 1)
            prefix = start + padding + field
            tail = json.dumps(separator + "cache" + separator + "diagnostic-details.json")[1:] + "}"
            body = prefix + encoded + tail
            self.assertTrue(body[:limit].endswith("Alice Smit"))
            with _ReadyServer(200, body.encode("utf-8")) as srv:
                for local in (False, True):
                    with self.subTest(home=home, local=local):
                        args = ["--home", home, "--probe-daemon", srv.url, "--json"]
                        _, out, err = _run_cli(args + (["--show-local-paths"] if local else []))
                        self.assertEqual(err, "")
                        probe = json.loads(out)["checks"]["daemon_probe"]
                        self.assertEqual(probe["status"], "pass")
                        expected = prefix.replace("abcdefghij", doctor.REDACTED) + (encoded if local else "~") + tail
                        self.assertEqual(probe["body_excerpt"], expected[:limit])
                        self.assertNotIn("abcdefghij", out)

    def test_direct_probe_masks_a_failed_payload_but_validates_original_bytes(self) -> None:
        profile = "/home/" + "Alice Smith"
        payload = {"schema_version": 1, "ready": False, "api_key": "fixture-secret", "path": profile + "/bin"}
        probe = self._probe(200, json.dumps(payload).encode("utf-8"))
        self.assertEqual(probe["reason"], "readiness_not_ready")
        self.assertIn('"~/bin"', probe["body_excerpt"])
        self.assertIn(doctor.REDACTED, probe["body_excerpt"])
        self.assertNotIn("fixture-secret", probe["body_excerpt"])

    def test_readiness_masks_unicode_profile_labels_in_quoted_options(self) -> None:
        root = "/Users"
        command = f'python "--home={root}/Maria d’Ávila (Équipe)/hook.py"'
        payload = {"schema_version": 1, "ready": True, "command": command}
        with _ReadyServer(200, json.dumps(payload).encode("utf-8")) as server:
            for local in (False, True):
                args = ["--json", "--home", root + "/Maria", "--probe-daemon", server.url]
                _, out, err = _run_cli(args + (["--show-local-paths"] if local else []))
                self.assertEqual(err, "")
                probe = json.loads(out)["checks"]["daemon_probe"]
                self.assertEqual(probe["status"], "pass")
                expected = command if local else 'python "--home=~/hook.py"'
                self.assertEqual(json.loads(probe["body_excerpt"])["command"], expected)

    def test_readiness_masks_profile_hyphens_and_escaped_forward_slashes(self) -> None:
        root = "/Users"
        with _ReadyServer() as server:
            for name in ("Maria (Équipe - Lyon)", "Maria d’Ávila (Équipe)"):
                home = f"{root}/{name}"
                for prefix, suffix in (('python "--home=', '/hook.py"'), ('PATH="bin;', '/bin;tools"')):
                    command = prefix + home + suffix
                    payload = {"schema_version": 1, "ready": True, "command": command}
                    for slash in ("/", r"\/", r"\u002f"):
                        server.body = json.dumps(payload).replace("/", slash).encode()
                        for configured in (home, root + "/Maria"):
                            with self.subTest(command=command, slash=slash, configured=configured):
                                args = ["--json", "--home", configured, "--probe-daemon", server.url]
                                _, out, err = _run_cli(args)
                                self.assertEqual(err, "")
                                probe = json.loads(out)["checks"]["daemon_probe"]
                                self.assertEqual(probe["status"], "pass")
                                excerpt = json.loads(probe["body_excerpt"])
                                self.assertEqual(excerpt["command"], prefix + "~" + suffix)

    def test_readiness_masks_equivalent_windows_file_urls(self) -> None:
        with _ReadyServer() as server:
            for home, url, masked in (
                (r"D:\Profiles\Alice Smith", "file:///D:/Profiles/Alice%20Smith/hook.py", "file:///~/hook.py"),
                (r"\\server\staff\Alice Smith", "file://server/staff/Alice%20Smith/hook.py", "file://~/hook.py"),
            ):
                homes = doctor.home_pattern(PureWindowsPath(home))
                payload = json.dumps({"schema_version": 1, "ready": True, "url": url})
                for slash in ("/", r"\/", r"\u002f", r"\u002F"):
                    server.body = payload.replace("/", slash).encode()
                    with self.subTest(url=url, slash=slash):
                        probe = doctor.check_daemon_probe(server.url, homes=homes)
                        self.assertEqual(probe["status"], "pass")
                        self.assertEqual(json.loads(probe["body_excerpt"]), json.loads(payload.replace(url, masked)))

    def test_readiness_decodes_commands_before_masking(self) -> None:
        home = "/Users/" + "Maria"
        custom = "/srv/profiles/Lee"
        cases = [
            (home, home + r'\ \"MJ\"\ Lyon/bin/python --version', "~/bin/python --version"),
            (home, "PATH=/usr/bin:" + home + r"\ \(Work\) python --version", "PATH=/usr/bin:~ python --version"),
        ]
        for gap in ("\t", "\n", "\r", " ", "\u00a0"):
            cases.append((custom, f"python{gap}{custom}/hook.py", f"python{gap}~/hook.py"))
        with _ReadyServer() as server:
            for configured, command, masked in cases:
                payload = {"schema_version": 1, "ready": True, "cmd": command}
                body = json.dumps(payload, separators=(",", ":"))
                escaped = body.replace(r"\\", r"\u005c").replace("(", r"\u0028").replace(")", r"\u0029")
                for wire in (body, escaped, escaped.replace(" ", r"\u0020").replace("/", r"\/")):
                    server.body = wire.encode()
                    for local in (False, True):
                        with self.subTest(wire=wire, local=local):
                            args = ["--json", "--home", configured, "--probe-daemon", server.url]
                            _, out, err = _run_cli(args + (["--show-local-paths"] if local else []))
                            self.assertEqual(err, "")
                            probe = json.loads(out)["checks"]["daemon_probe"]
                            self.assertEqual(probe["status"], "pass")
                            self.assertEqual(json.loads(probe["body_excerpt"])["cmd"], command if local else masked)

    def test_readiness_masks_nested_keys_values_and_secrets(self) -> None:
        home = "/srv/profiles/Lee"
        nested = [{home + "/config": [home + "/bin", "Bearer abcdefghij"], "access_token": "hidden"}]
        payload = {"schema_version": 1, "ready": True, "nested": nested}
        body = json.dumps(payload).replace("Lee", r"\u004cee").replace("token", r"t\u006fken")
        with _ReadyServer(200, body.encode()) as server:
            for local in (False, True):
                homes = None if local else doctor.home_pattern(Path(home))
                probe = doctor.check_daemon_probe(server.url, homes=homes)
                self.assertEqual(probe["status"], "pass")
                shown = home if local else "~"
                expected = [{shown + "/config": [shown + "/bin", "Bearer " + doctor.REDACTED],
                             "access_token": doctor.REDACTED}]
                self.assertEqual(json.loads(probe["body_excerpt"])["nested"], expected)

    def test_readiness_fallback_masks_raw_escaped_text(self) -> None:
        home = "/srv/profiles/Lee"
        standard = "/Users/" + "Maria"
        cases = [(f"python{gap}{home}/hook.py", f"python{gap}~/hook.py")
                 for gap in ("\t", r"\t", r"\n", r"\u0020")]
        cases.append(("PATH=/usr/bin:" + standard + r"\u005c \u005c\u0028Work\u005c\u0029 python --version",
                      "PATH=/usr/bin:~ python --version"))
        with _ReadyServer() as server:
            for text, masked in cases:
                with self.subTest(text=text):
                    server.body = (text + " Bearer abcdefghij").encode()
                    probe = doctor.check_daemon_probe(server.url, homes=doctor.home_pattern(Path(home)))
                    self.assertEqual(probe["reason"], "readiness_body_not_json")
                    self.assertEqual(probe["body_excerpt"], masked + " Bearer " + doctor.REDACTED)

    def test_unrenderable_excerpts_do_not_change_readiness_validation(self) -> None:
        with _ReadyServer() as server:
            for extra in (b"1e9999", b"NaN", b"[" * 2000 + b"]" * 2000):
                with self.subTest(extra=extra[:10]):
                    server.body = b'{"schema_version":1,"ready":true,"extra":' + extra + b"}"
                    # JSON decoder nesting limits vary across Python versions.
                    reason = doctor.validate_readiness_body(server.body)
                    probe = doctor.check_daemon_probe(server.url)
                    self.assertEqual(probe["reason"], reason)
                    self.assertEqual(probe["status"], "pass" if reason is None else "fail")
                    self.assertEqual(probe["body_excerpt"], doctor.REDACTED)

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
        for bad_timeout in ("0", "-1", "2.5", "nan"):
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

    def test_nan_timeout_fails_before_inspecting_the_installation(self) -> None:
        for probe in ([], ["--probe-daemon", "http://127.0.0.1:1234"]):
            with self.subTest(probe=probe), mock.patch.object(doctor, "check_binaries") as check_binaries:
                code, out, _ = _run_cli(["--home", str(self.tmp), "--install-dir", str(self.tmp),
                                         *probe, "--daemon-timeout", "nan", "--json"])
                self.assertEqual(code, 2)
                self.assertIn("timeout", json.loads(out)["error"])
                check_binaries.assert_not_called()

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
