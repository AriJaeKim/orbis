"""Readiness response and masking cases for RustLiveDoctorTests."""
from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
import io
import json
from pathlib import Path, PureWindowsPath

import rust_live_doctor as doctor
from .doctor_ready_server import READY_OK_BODY, _ReadyServer


def _run_cli(argv: list[str]) -> tuple[int, str, str]:
    out = io.StringIO()
    err = io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        code = doctor.main(argv)
    return code, out.getvalue(), err.getvalue()


class DoctorReadinessCases:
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
