#!/usr/bin/env python3
"""Standalone post-cutover live Rust health doctor for Fleet Watch.

Verifies that a Fleet Watch installation has cleanly cut over to the Rust
binaries (`fleet-watch`, `fw-daemon`, `fw-hook-shim`, `fw-mcp`), that Claude
Code hooks and MCP server registrations point to the Rust binaries with no
legacy Python entries remaining, optionally verifies a rollback SHA-256
manifest, and optionally probes the local daemon's `/v1/ready` endpoint over
loopback only.

Exit codes:
    0: PASS (all enabled checks passed)
    1: FAIL (one or more enabled checks failed)
    2: Invalid CLI arguments or configuration (e.g., non-loopback daemon URL)
"""

from __future__ import annotations

import argparse
import hashlib
import ipaddress
import json
import os
from pathlib import Path
import re
import shlex
import sys
from typing import Any
import urllib.error
import urllib.parse
import urllib.request


SCHEMA_VERSION = 1
REQUIRED_BINARIES: tuple[str, ...] = (
    "fleet-watch",
    "fw-daemon",
    "fw-hook-shim",
    "fw-mcp",
)
MCP_SERVER_NAMES: frozenset[str] = frozenset({"cuw", "fleet-watch", "fw"})
ALLOWED_LOOPBACK_HOSTS: frozenset[str] = frozenset({"127.0.0.1", "::1", "localhost"})
DEFAULT_DAEMON_URL = "http://127.0.0.1:0"
MAX_DAEMON_TIMEOUT_S = 2.0
MAX_PROBE_BODY_BYTES = 65536
# `/v1/ready` body schema versions this doctor understands (fw-daemon http.rs SCHEMA_VERSION).
SUPPORTED_READY_SCHEMA_VERSIONS = frozenset({1})
# Probe failure kinds: HTTP status problems stay separate from bad readiness payloads.
PROBE_FAILURE_HTTP_STATUS = "http_status"
PROBE_FAILURE_READINESS_PAYLOAD = "readiness_payload"
PROBE_FAILURE_CONNECTION = "connection"
PROBE_EXCERPT_CHARS = 200
MAX_JSON_FILE_BYTES = 8 * 1024 * 1024
HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$")

REDACTED = "[REDACTED]"

_SENSITIVE_KEY_TOKENS: tuple[str, ...] = (
    "authorization",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "client_secret",
    "private_key",
    "password",
    "passwd",
    "secret",
    "bearer",
    "token",
)

_REDACT_PATTERNS: tuple[tuple[re.Pattern[str], str], ...] = (
    # Auth schemes (Bearer / Basic / Token)
    (
        re.compile(r"(?i)\b(Bearer|Basic|Token)\s+[A-Za-z0-9._~+/=-]{4,}"),
        rf"\1 {REDACTED}",
    ),
    # Authorization header lines
    (
        re.compile(r"(?i)(\bAuthorization\s*:\s*)(?:[^\r\n,;\"]+)", re.ASCII),
        rf"\1{REDACTED}",
    ),
    # Key=value or "key": "value" patterns for api_key, token, secret, password, authorization
    (
        re.compile(
            r"""(?i)(["']?(?:x[-_])?(?:authorization|api[-_]?key|apikey|access[-_]?token|refresh[-_]?token|client[-_]?secret|password|passwd|secret|token)["']?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;}\]]+)"""
        ),
        rf"\1{REDACTED}",
    ),
    # Common provider token formats
    (
        re.compile(
            r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}"
            r"|sk-(?:ant-|proj-)?[A-Za-z0-9_-]{16,}|xox[baprs]-[A-Za-z0-9-]{12,}"
            r"|(?:AKIA|ASIA)[A-Z0-9]{16}|AIza[A-Za-z0-9_-]{20,})\b"
        ),
        REDACTED,
    ),
)

_PYTHON_EXECUTABLES: frozenset[str] = frozenset(
    {
        "python",
        "python.exe",
        "python3",
        "python3.exe",
        "pythonw",
        "pythonw.exe",
        "py",
        "py.exe",
    }
)


class ConfigError(ValueError):
    """Raised on invalid CLI arguments or configuration (exit code 2)."""


def redact_text(value: str) -> str:
    """Redact secrets, tokens, bearer values, and Authorization/api_key fields."""
    text = str(value)
    for pattern, repl in _REDACT_PATTERNS:
        text = pattern.sub(repl, text)
    return text


def _is_sensitive_key(key: str) -> bool:
    norm = key.strip().lower().replace("-", "_")
    return any(tok in norm for tok in _SENSITIVE_KEY_TOKENS)


def redact_obj(obj: Any) -> Any:
    """Recursively redact sensitive keys and string values in a JSON-compatible object."""
    if isinstance(obj, dict):
        cleaned: dict[str, Any] = {}
        for k, v in obj.items():
            key_str = str(k)
            if _is_sensitive_key(key_str):
                cleaned[key_str] = REDACTED
            else:
                cleaned[key_str] = redact_obj(v)
        return cleaned
    if isinstance(obj, list):
        return [redact_obj(item) for item in obj]
    if isinstance(obj, tuple):
        return [redact_obj(item) for item in obj]
    if isinstance(obj, str):
        return redact_text(obj)
    return obj


def _read_json_file(path: Path) -> tuple[Any | None, str | None]:
    """Read a UTF-8 (or UTF-8-SIG) JSON file with a size bound."""
    try:
        if not path.exists():
            return None, "missing"
        if not path.is_file():
            return None, "not_a_file"
        size = path.stat().st_size
        if size > MAX_JSON_FILE_BYTES:
            return None, "file_too_large"
        raw = path.read_text(encoding="utf-8-sig")
    except OSError as exc:
        return None, redact_text(f"read_error: {exc}")
    except UnicodeDecodeError:
        return None, "invalid_utf8"
    try:
        data = json.loads(raw)
    except json.JSONDecodeError as exc:
        return None, redact_text(f"invalid_json: {exc.msg}")
    return data, None


def _tokenize_command(cmd: str) -> list[str]:
    """Split a shell command string into tokens without executing anything."""
    try:
        return shlex.split(cmd, posix=(os.name != "nt"))
    except ValueError:
        return cmd.strip().split()


def _token_basename(token: str) -> str:
    cleaned = token.strip().strip('"').strip("'")
    if not cleaned:
        return ""
    # Handle both POSIX and Windows separators regardless of host OS.
    parts = re.split(r"[\\/]", cleaned)
    return parts[-1].lower() if parts else ""


def _is_python_command(tokens: list[str]) -> bool:
    if not tokens:
        return False
    first = _token_basename(tokens[0])
    if first in _PYTHON_EXECUTABLES or re.fullmatch(r"python3\.\d+(?:\.exe)?", first):
        return True
    for tok in tokens:
        base = _token_basename(tok)
        if base.endswith(".py") or base.endswith(".pyw"):
            return True
    return False


def _references_binary(tokens: list[str], binary_stem: str) -> bool:
    targets = {binary_stem.lower(), f"{binary_stem.lower()}.exe"}
    for tok in tokens:
        if _token_basename(tok) in targets:
            return True
    return False


def check_binaries(install_dir: Path) -> dict[str, Any]:
    """Check presence, non-empty size, and executable status of Rust binaries."""
    if not install_dir.exists():
        return {
            "status": "fail",
            "install_dir": str(install_dir),
            "reason": "install_dir_missing",
            "binaries": {
                name: {
                    "ok": False,
                    "present": False,
                    "executable": False,
                    "size_bytes": 0,
                    "path": None,
                    "reason": "install_dir_missing",
                }
                for name in REQUIRED_BINARIES
            },
        }
    if not install_dir.is_dir():
        return {
            "status": "fail",
            "install_dir": str(install_dir),
            "reason": "install_dir_not_a_directory",
            "binaries": {
                name: {
                    "ok": False,
                    "present": False,
                    "executable": False,
                    "size_bytes": 0,
                    "path": None,
                    "reason": "install_dir_not_a_directory",
                }
                for name in REQUIRED_BINARIES
            },
        }

    results: dict[str, dict[str, Any]] = {}
    all_ok = True
    for name in REQUIRED_BINARIES:
        candidates = (
            (install_dir / f"{name}.exe", install_dir / name)
            if os.name == "nt"
            else (install_dir / name, install_dir / f"{name}.exe")
        )
        found: Path | None = None
        for cand in candidates:
            if cand.exists():
                found = cand
                break

        if found is None:
            all_ok = False
            results[name] = {
                "ok": False,
                "present": False,
                "executable": False,
                "size_bytes": 0,
                "path": None,
                "reason": "missing",
            }
            continue

        if not found.is_file():
            all_ok = False
            results[name] = {
                "ok": False,
                "present": False,
                "executable": False,
                "size_bytes": 0,
                "path": str(found),
                "reason": "not_a_file",
            }
            continue

        try:
            size_bytes = found.stat().st_size
        except OSError as exc:
            all_ok = False
            results[name] = {
                "ok": False,
                "present": True,
                "executable": False,
                "size_bytes": 0,
                "path": str(found),
                "reason": redact_text(f"stat_error: {exc}"),
            }
            continue

        executable = bool(os.access(found, os.X_OK))
        reason: str | None = None
        if size_bytes <= 0:
            reason = "empty_file"
        elif not executable:
            reason = "not_executable"

        ok = reason is None
        if not ok:
            all_ok = False
        results[name] = {
            "ok": ok,
            "present": True,
            "executable": executable,
            "size_bytes": size_bytes,
            "path": str(found),
            "reason": reason,
        }

    return {
        "status": "pass" if all_ok else "fail",
        "install_dir": str(install_dir),
        "reason": None if all_ok else "binary_check_failed",
        "binaries": results,
    }


def check_claude_hooks(home: Path) -> dict[str, Any]:
    """Verify ~/.claude/settings.json hook entries reference fw-hook-shim."""
    settings_path = home / ".claude" / "settings.json"
    data, err = _read_json_file(settings_path)
    if err is not None:
        return {
            "status": "fail",
            "path": str(settings_path),
            "reason": err,
            "total_hook_count": 0,
            "rust_hook_count": 0,
            "legacy_python_hook_count": 0,
            "legacy_python_hooks": [],
        }
    if not isinstance(data, dict):
        return {
            "status": "fail",
            "path": str(settings_path),
            "reason": "invalid_schema: root must be a JSON object",
            "total_hook_count": 0,
            "rust_hook_count": 0,
            "legacy_python_hook_count": 0,
            "legacy_python_hooks": [],
        }

    hooks_root = data.get("hooks")
    if not isinstance(hooks_root, dict):
        return {
            "status": "fail",
            "path": str(settings_path),
            "reason": "missing_hooks_section",
            "total_hook_count": 0,
            "rust_hook_count": 0,
            "legacy_python_hook_count": 0,
            "legacy_python_hooks": [],
        }

    total_hook_count = 0
    rust_hook_count = 0
    legacy_python_hooks: list[dict[str, str]] = []

    for event_name in sorted(hooks_root.keys(), key=str):
        groups = hooks_root[event_name]
        if not isinstance(groups, list):
            continue
        for group in groups:
            if not isinstance(group, dict):
                continue
            nested = group.get("hooks")
            entries = nested if isinstance(nested, list) else ([group] if "command" in group else [])
            for entry in entries:
                if not isinstance(entry, dict):
                    continue
                cmd = entry.get("command")
                if not isinstance(cmd, str) or not cmd.strip():
                    continue
                total_hook_count += 1
                tokens = _tokenize_command(cmd)
                if _references_binary(tokens, "fw-hook-shim"):
                    rust_hook_count += 1
                elif _is_python_command(tokens):
                    legacy_python_hooks.append(
                        {
                            "event": str(event_name),
                            "command": redact_text(cmd.strip()),
                        }
                    )

    legacy_count = len(legacy_python_hooks)
    if rust_hook_count == 0:
        status = "fail"
        reason: str | None = "no_rust_hooks_found"
    elif legacy_count > 0:
        status = "fail"
        reason = "legacy_python_hooks_present"
    else:
        status = "pass"
        reason = None

    return {
        "status": status,
        "path": str(settings_path),
        "reason": reason,
        "total_hook_count": total_hook_count,
        "rust_hook_count": rust_hook_count,
        "legacy_python_hook_count": legacy_count,
        "legacy_python_hooks": legacy_python_hooks,
    }


def check_claude_mcp(home: Path) -> dict[str, Any]:
    """Verify ~/.claude.json MCP server entry for cuw/fleet-watch references fw-mcp."""
    claude_json_path = home / ".claude.json"
    data, err = _read_json_file(claude_json_path)
    if err is not None:
        return {
            "status": "fail",
            "path": str(claude_json_path),
            "reason": err,
            "matched_servers": [],
            "rust_mcp_count": 0,
            "legacy_python_mcp_count": 0,
        }
    if not isinstance(data, dict):
        return {
            "status": "fail",
            "path": str(claude_json_path),
            "reason": "invalid_schema: root must be a JSON object",
            "matched_servers": [],
            "rust_mcp_count": 0,
            "legacy_python_mcp_count": 0,
        }

    mcp_servers = data.get("mcpServers")
    if not isinstance(mcp_servers, dict):
        return {
            "status": "fail",
            "path": str(claude_json_path),
            "reason": "missing_mcp_servers_section",
            "matched_servers": [],
            "rust_mcp_count": 0,
            "legacy_python_mcp_count": 0,
        }

    matched_servers: list[dict[str, Any]] = []
    rust_count = 0
    legacy_count = 0

    for server_name in sorted(mcp_servers.keys(), key=str):
        if str(server_name).strip().lower() not in MCP_SERVER_NAMES:
            continue
        entry = mcp_servers[server_name]
        if not isinstance(entry, dict):
            matched_servers.append(
                {
                    "name": str(server_name),
                    "classification": "invalid",
                    "command": "",
                }
            )
            continue

        raw_command = entry.get("command", "")
        raw_args = entry.get("args", [])
        cmd_str = raw_command if isinstance(raw_command, str) else ""
        args_list = [str(a) for a in raw_args] if isinstance(raw_args, list) else []

        tokens = _tokenize_command(cmd_str) + args_list
        cmd_base = _token_basename(cmd_str)
        if cmd_base in {"fw-mcp", "fw-mcp.exe"}:
            classification = "rust"
            rust_count += 1
        elif _is_python_command(tokens):
            classification = "legacy_python"
            legacy_count += 1
        else:
            classification = "other"

        matched_servers.append(
            {
                "name": str(server_name),
                "classification": classification,
                "command": redact_text(cmd_str),
            }
        )

    if not matched_servers:
        status = "fail"
        reason: str | None = "no_fleet_watch_mcp_entry"
    elif legacy_count > 0:
        status = "fail"
        reason = "legacy_python_mcp_entry"
    elif rust_count != len(matched_servers):
        status = "fail"
        reason = "non_rust_mcp_entry"
    else:
        status = "pass"
        reason = None

    return {
        "status": status,
        "path": str(claude_json_path),
        "reason": reason,
        "matched_servers": matched_servers,
        "rust_mcp_count": rust_count,
        "legacy_python_mcp_count": legacy_count,
    }


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _parse_manifest_entries(data: Any) -> tuple[list[tuple[str, str]] | None, str | None]:
    """Validate rollback manifest JSON schema and extract (backup_path, sha256) pairs."""
    if not isinstance(data, dict):
        return None, "invalid_schema: manifest root must be a JSON object"

    if "schema_version" in data:
        sv = data["schema_version"]
        if isinstance(sv, bool) or not isinstance(sv, int) or sv < 1:
            return None, "invalid_schema: schema_version must be a positive integer"

    files = data.get("files")
    if files is None:
        return None, "invalid_schema: missing required 'files' field"

    entries: list[tuple[str, str]] = []
    if isinstance(files, list):
        if not files:
            return None, "invalid_schema: 'files' list must not be empty"
        for idx, item in enumerate(files):
            if not isinstance(item, dict):
                return None, f"invalid_schema: files[{idx}] must be an object"
            raw_path = item.get("backup_path", item.get("path"))
            raw_sha = item.get("sha256")
            if not isinstance(raw_path, str) or not raw_path.strip():
                return None, f"invalid_schema: files[{idx}] missing valid backup_path/path"
            if not isinstance(raw_sha, str) or not HEX64_RE.fullmatch(raw_sha.strip()):
                return None, f"invalid_schema: files[{idx}] missing valid 64-hex sha256"
            entries.append((raw_path.strip(), raw_sha.strip().lower()))
    elif isinstance(files, dict):
        if not files:
            return None, "invalid_schema: 'files' object must not be empty"
        for raw_path, spec in sorted(files.items(), key=lambda kv: str(kv[0])):
            if not isinstance(raw_path, str) or not raw_path.strip():
                return None, "invalid_schema: empty path key in 'files'"
            if isinstance(spec, str):
                raw_sha = spec
            elif isinstance(spec, dict):
                raw_sha = spec.get("sha256")
            else:
                return None, f"invalid_schema: invalid entry for {raw_path!r}"
            if not isinstance(raw_sha, str) or not HEX64_RE.fullmatch(raw_sha.strip()):
                return None, f"invalid_schema: invalid 64-hex sha256 for {raw_path!r}"
            entries.append((raw_path.strip(), raw_sha.strip().lower()))
    else:
        return None, "invalid_schema: 'files' must be a list or object"

    entries.sort(key=lambda pair: pair[0])
    return entries, None


def check_manifest(manifest_path: Path | None) -> dict[str, Any]:
    """Optionally validate rollback manifest JSON schema and backup SHA-256 digests."""
    if manifest_path is None:
        return {
            "status": "skipped",
            "path": None,
            "reason": "not_requested",
            "verified_count": 0,
            "total_count": 0,
            "entries": [],
        }

    data, err = _read_json_file(manifest_path)
    if err is not None:
        return {
            "status": "fail",
            "path": str(manifest_path),
            "reason": err,
            "verified_count": 0,
            "total_count": 0,
            "entries": [],
        }

    parsed, schema_err = _parse_manifest_entries(data)
    if schema_err is not None or parsed is None:
        return {
            "status": "fail",
            "path": str(manifest_path),
            "reason": schema_err or "invalid_schema",
            "verified_count": 0,
            "total_count": 0,
            "entries": [],
        }

    base_dir = manifest_path.resolve().parent
    checked: list[dict[str, Any]] = []
    verified_count = 0
    all_ok = True

    for raw_path, expected_sha in parsed:
        candidate = Path(raw_path).expanduser()
        if not candidate.is_absolute():
            candidate = base_dir / candidate

        if not candidate.exists():
            all_ok = False
            checked.append(
                {
                    "path": raw_path,
                    "expected_sha256": expected_sha,
                    "actual_sha256": None,
                    "ok": False,
                    "reason": "missing_backup_file",
                }
            )
            continue

        if not candidate.is_file():
            all_ok = False
            checked.append(
                {
                    "path": raw_path,
                    "expected_sha256": expected_sha,
                    "actual_sha256": None,
                    "ok": False,
                    "reason": "not_a_file",
                }
            )
            continue

        try:
            actual_sha = _sha256_file(candidate)
        except OSError as exc:
            all_ok = False
            checked.append(
                {
                    "path": raw_path,
                    "expected_sha256": expected_sha,
                    "actual_sha256": None,
                    "ok": False,
                    "reason": redact_text(f"read_error: {exc}"),
                }
            )
            continue

        if actual_sha == expected_sha:
            verified_count += 1
            checked.append(
                {
                    "path": raw_path,
                    "expected_sha256": expected_sha,
                    "actual_sha256": actual_sha,
                    "ok": True,
                    "reason": None,
                }
            )
        else:
            all_ok = False
            checked.append(
                {
                    "path": raw_path,
                    "expected_sha256": expected_sha,
                    "actual_sha256": actual_sha,
                    "ok": False,
                    "reason": "sha256_mismatch",
                }
            )

    return {
        "status": "pass" if all_ok else "fail",
        "path": str(manifest_path),
        "reason": None if all_ok else "manifest_verification_failed",
        "verified_count": verified_count,
        "total_count": len(parsed),
        "entries": checked,
    }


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


def check_daemon_probe(probe_url: str | None, timeout_s: float = MAX_DAEMON_TIMEOUT_S) -> dict[str, Any]:
    """Optionally probe loopback daemon GET /v1/ready with timeout <= 2s."""
    if probe_url is None:
        return {
            "status": "skipped",
            "url": None,
            "http_status": None,
            "reason": "not_requested",
        }

    ready_url = validate_loopback_daemon_url(probe_url)
    if timeout_s <= 0 or timeout_s > MAX_DAEMON_TIMEOUT_S:
        raise ConfigError(f"daemon probe timeout must be in (0, {MAX_DAEMON_TIMEOUT_S}], got {timeout_s}")

    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirectHandler())
    req = urllib.request.Request(ready_url, method="GET", headers={"Accept": "application/json"})
    try:
        with opener.open(req, timeout=timeout_s) as resp:
            http_status = int(getattr(resp, "status", resp.getcode()))
            # One byte past the ceiling tells "exactly at the limit" from "over it".
            body_bytes = resp.read(MAX_PROBE_BODY_BYTES + 1)
    except urllib.error.HTTPError as exc:
        exc.close()
        return {
            "status": "fail",
            "url": ready_url,
            "http_status": int(exc.code),
            "failure_kind": PROBE_FAILURE_HTTP_STATUS,
            "reason": redact_text(f"http_error_{exc.code}"),
        }
    except (urllib.error.URLError, TimeoutError, OSError) as exc:
        return {
            "status": "fail",
            "url": ready_url,
            "http_status": None,
            "failure_kind": PROBE_FAILURE_CONNECTION,
            "reason": redact_text(f"connection_error: {exc}"),
        }

    oversized = len(body_bytes) > MAX_PROBE_BODY_BYTES
    body_bytes = body_bytes[:MAX_PROBE_BODY_BYTES]
    body_text = redact_text(body_bytes.decode("utf-8", errors="replace").strip())
    result: dict[str, Any] = {
        "status": "fail",
        "url": ready_url,
        "http_status": http_status,
        "body_excerpt": body_text[:PROBE_EXCERPT_CHARS],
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


def run_doctor(
    *,
    home: Path,
    install_dir: Path,
    manifest: Path | None = None,
    probe_daemon_url: str | None = None,
    daemon_timeout_s: float = MAX_DAEMON_TIMEOUT_S,
) -> tuple[dict[str, Any], int]:
    """Run all configured health checks and return (redacted_report, exit_code)."""
    # Validate probe URL / timeout before running checks so config errors exit 2 cleanly.
    if probe_daemon_url is not None:
        validate_loopback_daemon_url(probe_daemon_url)
        if daemon_timeout_s <= 0 or daemon_timeout_s > MAX_DAEMON_TIMEOUT_S:
            raise ConfigError(
                f"daemon probe timeout must be in (0, {MAX_DAEMON_TIMEOUT_S}], got {daemon_timeout_s}"
            )

    checks: dict[str, dict[str, Any]] = {
        "binaries": check_binaries(install_dir),
        "claude_hooks": check_claude_hooks(home),
        "claude_mcp": check_claude_mcp(home),
        "manifest": check_manifest(manifest),
        "daemon_probe": check_daemon_probe(probe_daemon_url, timeout_s=daemon_timeout_s),
    }

    overall_pass = all(c["status"] in {"pass", "skipped"} for c in checks.values())
    report = redact_obj(
        {
            "schema_version": SCHEMA_VERSION,
            "overall": "pass" if overall_pass else "fail",
            "checks": checks,
        }
    )
    return report, (0 if overall_pass else 1)


def format_human_summary(report: dict[str, Any]) -> str:
    """Format a concise human-readable summary of the doctor report."""
    lines = [f"Fleet Watch Rust Live Doctor: {str(report['overall']).upper()}"]
    checks = report.get("checks", {})
    for name in ("binaries", "claude_hooks", "claude_mcp", "manifest", "daemon_probe"):
        check = checks.get(name, {})
        status = str(check.get("status", "unknown")).upper()
        reason = check.get("reason")
        detail = ""
        if name == "binaries":
            bins = check.get("binaries", {})
            ok_count = sum(1 for b in bins.values() if b.get("ok"))
            detail = f"({ok_count}/{len(REQUIRED_BINARIES)} ok)"
        elif name == "claude_hooks":
            detail = (
                f"(rust={check.get('rust_hook_count', 0)}, "
                f"legacy_python={check.get('legacy_python_hook_count', 0)})"
            )
        elif name == "claude_mcp":
            detail = (
                f"(rust={check.get('rust_mcp_count', 0)}, "
                f"legacy_python={check.get('legacy_python_mcp_count', 0)})"
            )
        elif name == "manifest" and status != "SKIPPED":
            detail = f"({check.get('verified_count', 0)}/{check.get('total_count', 0)} verified)"
        elif name == "daemon_probe" and status != "SKIPPED":
            detail = f"(url={check.get('url')}, http={check.get('http_status')})"

        suffix = f" - {reason}" if reason and status != "SKIPPED" else ""
        space = f" {detail}" if detail else ""
        lines.append(f"  [{status}] {name}{space}{suffix}")
    return "\n".join(lines) + "\n"


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="rust_live_doctor.py",
        description="Post-cutover live Rust health doctor for Fleet Watch.",
    )
    parser.add_argument(
        "--home",
        default="~",
        help="User home directory containing .claude/settings.json and .claude.json (default: ~).",
    )
    parser.add_argument(
        "--install-dir",
        default=None,
        help="Directory containing Rust binaries (default: <home>/.fleet-watch/bin).",
    )
    parser.add_argument(
        "--manifest",
        default=None,
        help="Optional rollback SHA-256 manifest JSON path to verify.",
    )
    parser.add_argument(
        "--daemon-url",
        default=DEFAULT_DAEMON_URL,
        help=f"Loopback daemon base URL used with --probe-daemon (default: {DEFAULT_DAEMON_URL}).",
    )
    parser.add_argument(
        "--probe-daemon",
        nargs="?",
        const=True,
        default=None,
        metavar="URL",
        help="Probe loopback daemon GET /v1/ready (optionally passing URL directly).",
    )
    parser.add_argument(
        "--daemon-timeout",
        type=float,
        default=MAX_DAEMON_TIMEOUT_S,
        help=f"Daemon probe timeout in seconds, <= {MAX_DAEMON_TIMEOUT_S} (default: {MAX_DAEMON_TIMEOUT_S}).",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="as_json",
        help="Output deterministic JSON instead of human summary.",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    try:
        args = parser.parse_args(argv)
    except SystemExit as exc:
        code = exc.code if isinstance(exc.code, int) else 2
        return code

    if not str(args.home).strip():
        msg = "invalid --home: must not be empty"
        if args.as_json:
            sys.stdout.write(json.dumps({"error": msg, "overall": "error"}, indent=2, sort_keys=True) + "\n")
        else:
            sys.stderr.write(f"error: {msg}\n")
        return 2

    home = Path(args.home).expanduser()
    if args.install_dir is None:
        install_dir = home / ".fleet-watch" / "bin"
    else:
        if not str(args.install_dir).strip():
            msg = "invalid --install-dir: must not be empty"
            if args.as_json:
                sys.stdout.write(
                    json.dumps({"error": msg, "overall": "error"}, indent=2, sort_keys=True) + "\n"
                )
            else:
                sys.stderr.write(f"error: {msg}\n")
            return 2
        install_dir = Path(args.install_dir).expanduser()

    manifest: Path | None = None
    if args.manifest is not None:
        if not str(args.manifest).strip():
            msg = "invalid --manifest: must not be empty"
            if args.as_json:
                sys.stdout.write(
                    json.dumps({"error": msg, "overall": "error"}, indent=2, sort_keys=True) + "\n"
                )
            else:
                sys.stderr.write(f"error: {msg}\n")
            return 2
        manifest = Path(args.manifest).expanduser()

    probe_url: str | None = None
    if args.probe_daemon is True:
        probe_url = args.daemon_url
    elif isinstance(args.probe_daemon, str):
        probe_url = args.probe_daemon

    try:
        report, exit_code = run_doctor(
            home=home,
            install_dir=install_dir,
            manifest=manifest,
            probe_daemon_url=probe_url,
            daemon_timeout_s=args.daemon_timeout,
        )
    except ConfigError as exc:
        err_msg = redact_text(str(exc))
        if args.as_json:
            sys.stdout.write(
                json.dumps({"error": err_msg, "overall": "error"}, indent=2, sort_keys=True) + "\n"
            )
        else:
            sys.stderr.write(f"error: {err_msg}\n")
        return 2

    if args.as_json:
        sys.stdout.write(json.dumps(report, indent=2, sort_keys=True, ensure_ascii=True) + "\n")
    else:
        sys.stdout.write(format_human_summary(report))
    return exit_code


if __name__ == "__main__":
    raise SystemExit(main())
