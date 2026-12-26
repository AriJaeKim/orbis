"""Loopback daemon and readiness response validation."""
from __future__ import annotations
import errno
from functools import partial
import http.client
import io
import ipaddress
import json
import re
import select
import socket
import time
from typing import Any
import urllib.error
import urllib.parse
import urllib.request
from .doctor_common import (MAX_DAEMON_TIMEOUT_S, MAX_PROBE_BODY_BYTES, SUPPORTED_READY_SCHEMA_VERSIONS,
    PROBE_FAILURE_HTTP_STATUS, PROBE_FAILURE_READINESS_PAYLOAD, PROBE_FAILURE_CONNECTION,
    PROBE_EXCERPT_CHARS, REDACTED, ConfigError, _STANDARD_HOME, redact_obj, redact_text)


def validate_loopback_daemon_url(url: str) -> str:
    """Validate that daemon URL is strictly http(s) on 127.0.0.1, ::1, or localhost."""
    if not isinstance(url, str) or not url.strip():
        raise ConfigError("daemon URL must be a non-empty string")

    parsed = urllib.parse.urlsplit(url.strip())
    scheme = parsed.scheme.lower()
    if scheme not in {"http", "https"}:
        raise ConfigError(f"daemon URL scheme must be http or https, got {scheme!r}")
    if parsed.username is not None or parsed.password is not None:
        raise ConfigError("daemon URL must not contain embedded credentials")

    host = parsed.hostname
    if not host:
        raise ConfigError("daemon URL must include a loopback host (127.0.0.1, ::1, or localhost)")

    host_norm = host.lower().rstrip(".")
    is_allowed = False
    if host_norm == "localhost":
        is_allowed = True
    else:
        try:
            addr = ipaddress.ip_address(host_norm)
            if str(addr) in {"127.0.0.1", "::1"}:
                is_allowed = True
        except ValueError:
            is_allowed = False

    if not is_allowed:
        raise ConfigError(
            f"non-loopback daemon URL rejected (allowed: 127.0.0.1, ::1, localhost): {host!r}"
        )

    try:
        port = parsed.port
    except ValueError as exc:
        raise ConfigError(f"invalid port in daemon URL: {exc}") from exc

    if port is not None and (port <= 0 or port > 65535):
        raise ConfigError(f"daemon URL port must be 1..65535, got {port}")

    host_netloc = f"[{host_norm}]" if ":" in host_norm else host_norm
    netloc = f"{host_netloc}:{port}" if port is not None else host_netloc
    return urllib.parse.urlunsplit((scheme, netloc, "/v1/ready", "", ""))


class _NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        raise urllib.error.HTTPError(req.full_url, code, "redirect blocked", headers, fp)


class _DeadlineReader(io.RawIOBase):
    """Refresh the socket timeout below buffering, including for header lines."""

    def __init__(self, raw, sock, remaining):
        self.raw = raw
        self.sock = sock
        self.remaining = remaining

    def readable(self):
        return True

    def readinto(self, buffer):
        self.sock.settimeout(self.remaining())
        return self.raw.readinto(buffer)

    def close(self):
        self.raw.close()
        super().close()


class _DeadlineResponse(http.client.HTTPResponse):
    def __init__(self, sock, *args, remaining, **kwargs):
        super().__init__(sock, *args, **kwargs)
        self.fp = io.BufferedReader(_DeadlineReader(self.fp.detach(), sock, remaining))


class _DeadlineHandler(urllib.request.HTTPHandler, urllib.request.HTTPSHandler):
    """Use one budget for loopback connection attempts, TLS and response reads."""

    def __init__(self, deadline: float):
        super().__init__()
        self.deadline = deadline

    def remaining(self) -> float:
        budget = self.deadline - time.monotonic()
        if budget <= 0:
            raise TimeoutError("timed out")
        return budget

    def _connect_localhost(self, port, source_address):
        # On Windows a refused IPv6 connection alone can use the entire budget.
        pending = []
        try:
            for family, host in ((socket.AF_INET6, "::1"), (socket.AF_INET, "127.0.0.1")):
                sock = None
                try:
                    sock = socket.socket(family, socket.SOCK_STREAM)
                    sock.setblocking(False)
                    if source_address:
                        sock.bind(source_address)
                    code = sock.connect_ex((host, port))
                except OSError:
                    if sock is not None:
                        sock.close()
                    continue  # One address family may be unavailable.
                if code in (0, errno.EWOULDBLOCK, errno.EINPROGRESS, errno.EALREADY, errno.EINTR):
                    pending.append(sock)
                else:
                    sock.close()

            while pending:
                # Winsock signals failed connects in the exceptional set.
                _, writable, exceptional = select.select([], pending, pending, self.remaining())
                if not writable and not exceptional:
                    raise TimeoutError("timed out")
                for sock in dict.fromkeys(writable + exceptional):
                    error = sock.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR)
                    pending.remove(sock)
                    if not error:
                        return sock
                    sock.close()
            raise ConnectionRefusedError("no loopback address accepted the connection")
        finally:
            for sock in pending:
                sock.close()

    def _connect_tcp(self, address, timeout, source_address):
        # Keep the original hostname on HTTPSConnection for certificate checks.
        host, port = address
        if host == "localhost":
            sock = self._connect_localhost(port, source_address)
        else:
            sock = socket.create_connection(address, self.remaining(), source_address)
        try:
            # HTTPSConnection.connect wraps this socket and inherits its timeout.
            sock.settimeout(self.remaining())
            return sock
        except OSError:
            sock.close()
            raise

    def do_open(self, http_class, req, **kwargs):
        def connect(host, **options):
            conn = http_class(host, **options)
            conn._create_connection = self._connect_tcp
            conn.response_class = partial(_DeadlineResponse, remaining=self.remaining)
            try:
                conn.connect()
                conn.sock.settimeout(self.remaining())
                return conn
            except OSError:
                conn.close()
                raise

        return super().do_open(connect, req, **kwargs)


def _readiness_excerpt(body: bytes, homes: re.Pattern[str] | None) -> str:
    """Mask decoded JSON fields before truncation, independently of validation."""
    try:
        payload = json.loads(body)
        masked = redact_obj(payload, homes=homes)
        text = json.dumps(masked, separators=(",", ":"), allow_nan=False)
    except (json.JSONDecodeError, UnicodeDecodeError):
        # A failed or oversized response may contain plain text or partial JSON.
        text = redact_obj(body.decode("utf-8", errors="replace").strip(), homes=homes)
    except (ValueError, RecursionError):
        # Do not expose raw data if nesting or numeric limits prevent safe rendering.
        return REDACTED
    return text[:PROBE_EXCERPT_CHARS]


def check_daemon_probe(
    probe_url: str | None,
    timeout_s: float = MAX_DAEMON_TIMEOUT_S,
    *,
    homes: re.Pattern[str] | None = _STANDARD_HOME,
) -> dict[str, Any]:
    """Optionally probe loopback daemon GET /v1/ready with timeout <= 2s."""
    if probe_url is None:
        return {
            "status": "skipped",
            "url": None,
            "http_status": None,
            "reason": "not_requested",
        }

    ready_url = validate_loopback_daemon_url(probe_url)
    if not 0 < timeout_s <= MAX_DAEMON_TIMEOUT_S:
        raise ConfigError(f"daemon probe timeout must be in (0, {MAX_DAEMON_TIMEOUT_S}], got {timeout_s}")

    deadline = time.monotonic() + timeout_s
    handler = _DeadlineHandler(deadline)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirectHandler(), handler)
    req = urllib.request.Request(ready_url, method="GET", headers={"Accept": "application/json"})
    try:
        with opener.open(req, timeout=handler.remaining()) as resp:
            http_status = int(getattr(resp, "status", resp.getcode()))
            # One byte past the ceiling tells "exactly at the limit" from "over it".
            expected = resp.length
            body_bytes = resp.read(MAX_PROBE_BODY_BYTES + 1)
            # A bounded read can return a short but syntactically complete JSON body.
            if expected is not None and len(body_bytes) < min(expected, MAX_PROBE_BODY_BYTES + 1):
                raise http.client.IncompleteRead(body_bytes, expected - len(body_bytes))
        handler.remaining()
    except urllib.error.HTTPError as exc:
        exc.close()
        return {
            "status": "fail",
            "url": ready_url,
            "http_status": int(exc.code),
            "failure_kind": PROBE_FAILURE_HTTP_STATUS,
            "reason": redact_text(f"http_error_{exc.code}"),
        }
    except (http.client.HTTPException, OSError) as exc:
        reason = "timed out" if time.monotonic() >= deadline else str(exc)
        return {
            "status": "fail",
            "url": ready_url,
            "http_status": None,
            "failure_kind": PROBE_FAILURE_CONNECTION,
            "reason": redact_obj(f"connection_error: {reason}", homes=homes),
        }

    oversized = len(body_bytes) > MAX_PROBE_BODY_BYTES
    body_bytes = body_bytes[:MAX_PROBE_BODY_BYTES]
    result: dict[str, Any] = {
        "status": "fail",
        "url": ready_url,
        "http_status": http_status,
        "body_excerpt": _readiness_excerpt(body_bytes, homes),
    }
    if http_status != 200:
        result["failure_kind"] = PROBE_FAILURE_HTTP_STATUS
        result["reason"] = f"unexpected_http_status_{http_status}"
        return result
    if oversized:
        payload_error: str | None = f"readiness_body_too_large: over {MAX_PROBE_BODY_BYTES} bytes"
    else:
        payload_error = validate_readiness_body(body_bytes)
    if payload_error is not None:
        result["failure_kind"] = PROBE_FAILURE_READINESS_PAYLOAD
        result["reason"] = payload_error
        return result
    result["status"] = "pass"
    result["reason"] = None
    return result


def _reject_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for key, value in pairs:
        if key in out:
            raise ValueError(f"duplicate key {key!r}")
        out[key] = value
    return out


def _reject_json_constant(name: str) -> Any:
    raise ValueError(f"non-standard JSON constant {name}")


def validate_readiness_body(body: bytes) -> str | None:
    """Return None for a ready `/v1/ready` body, else a short failure reason.

    Ready means a UTF-8 JSON object whose integer `schema_version` is supported
    and whose `ready` is the boolean `true` (a truthy non-bool is not ready).
    """
    try:
        text = body.decode("utf-8")
    except UnicodeDecodeError:
        return "readiness_body_not_utf8"
    try:
        data = json.loads(
            text,
            object_pairs_hook=_reject_duplicate_keys,
            parse_constant=_reject_json_constant,
        )
    except (ValueError, RecursionError):
        return "readiness_body_not_json"
    if not isinstance(data, dict):
        return "readiness_body_not_object"
    version = data.get("schema_version")
    if isinstance(version, bool) or not isinstance(version, int) or version not in SUPPORTED_READY_SCHEMA_VERSIONS:
        return "readiness_schema_version_unsupported"
    if data.get("ready") is not True:
        return "readiness_not_ready"
    return None
