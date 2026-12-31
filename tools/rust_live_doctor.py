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
from runpy import run_path as _run_path
import re
import shlex
import sys
from typing import Any
import urllib.error
import urllib.parse
import urllib.request

# Load the guard by filename so it cannot come from another checkout.
_sibling_imports = _run_path(str(Path(__file__).resolve().parent / "checkout_imports.py"))["sibling_imports"]
with _sibling_imports(globals(),
                      'doctor_common', 'doctor_install', 'doctor_manifest', 'doctor_probe'):
    from .doctor_common import (SCHEMA_VERSION, REQUIRED_BINARIES, MCP_SERVER_NAMES,
        ALLOWED_LOOPBACK_HOSTS, DEFAULT_DAEMON_URL, MAX_DAEMON_TIMEOUT_S, MAX_PROBE_BODY_BYTES,
        SUPPORTED_READY_SCHEMA_VERSIONS, PROBE_FAILURE_HTTP_STATUS, PROBE_FAILURE_READINESS_PAYLOAD,
        PROBE_FAILURE_CONNECTION, PROBE_EXCERPT_CHARS, MAX_JSON_FILE_BYTES, HEX64_RE, REDACTED,
        _SENSITIVE_KEY_TOKENS, _REDACT_PATTERNS, _PYTHON_EXECUTABLES, ConfigError, redact_text,
        _is_sensitive_key, home_pattern, redact_obj, _read_json_file)
    from .doctor_install import (_tokenize_command, _token_basename, _is_python_command,
        _references_binary, check_binaries, check_claude_hooks, check_claude_mcp)
    from .doctor_manifest import (_sha256_file, _parse_manifest_entries, check_manifest)
    from .doctor_probe import (validate_loopback_daemon_url, _NoRedirectHandler, check_daemon_probe,
        _reject_duplicate_keys, _reject_json_constant, validate_readiness_body)


def resolve_daemon_url_from_local_api(home: Path, install_dir: Path | None = None) -> str:
    """Resolve loopback daemon base URL from `local-api.json` when `--daemon-url` is omitted."""
    candidates = [home / ".fleet-watch" / "daemon" / "local-api.json"]
    if install_dir is not None:
        sibling = install_dir.parent / "daemon" / "local-api.json"
        if sibling not in candidates:
            candidates.append(sibling)

    found: Path | None = next((p for p in candidates if p.is_file()), None)
    if found is None:
        raise ConfigError(
            "cannot resolve daemon URL: daemon/local-api.json not found; "
            "pass --daemon-url or --probe-daemon URL"
        )
    data, read_err = _read_json_file(found)
    if read_err is not None:
        raise ConfigError(f"cannot read daemon/local-api.json: {read_err}")
    if not isinstance(data, dict):
        raise ConfigError("daemon/local-api.json must contain a JSON object")

    raw_port = data.get("http_port")
    if raw_port is None:
        raise ConfigError(
            "daemon HTTP API is disabled or unavailable (daemon/local-api.json has no http_port); "
            "pass --daemon-url or --probe-daemon URL"
        )
    if type(raw_port) is not int or not (1 <= raw_port <= 65535):
        raise ConfigError(
            "daemon/local-api.json does not publish a valid loopback http_port (1..65535); "
            "pass --daemon-url or --probe-daemon URL"
        )
    return f"http://127.0.0.1:{raw_port}"


def run_doctor(
    *,
    home: Path,
    install_dir: Path,
    manifest: Path | None = None,
    probe_daemon_url: str | None = None,
    daemon_timeout_s: float = MAX_DAEMON_TIMEOUT_S,
    show_local_paths: bool = False,
) -> tuple[dict[str, Any], int]:
    """Run all configured health checks and return (redacted_report, exit_code)."""
    # Validate probe URL / timeout before running checks so config errors exit 2 cleanly.
    if probe_daemon_url is not None:
        validate_loopback_daemon_url(probe_daemon_url)
    if not 0 < daemon_timeout_s <= MAX_DAEMON_TIMEOUT_S:
        raise ConfigError(
            f"daemon probe timeout must be in (0, {MAX_DAEMON_TIMEOUT_S}], got {daemon_timeout_s}"
        )

    homes = None if show_local_paths else home_pattern(home)
    checks: dict[str, dict[str, Any]] = redact_obj(
        {
            "binaries": check_binaries(install_dir),
            "claude_hooks": check_claude_hooks(home),
            "claude_mcp": check_claude_mcp(home),
            "manifest": check_manifest(manifest),
        },
        homes=homes,
    )
    # The probe redacts its response before applying the excerpt limit.
    checks["daemon_probe"] = check_daemon_probe(probe_daemon_url, timeout_s=daemon_timeout_s, homes=homes)

    overall_pass = all(c["status"] in {"pass", "skipped"} for c in checks.values())
    report = {
        "schema_version": SCHEMA_VERSION,
        "overall": "pass" if overall_pass else "fail",
        "checks": checks,
    }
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
        help="Loopback daemon base URL used with --probe-daemon (default: resolved from daemon/local-api.json).",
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
        help="Output deterministic JSON with home directory prefixes replaced by ~.",
    )
    parser.add_argument(
        "--show-local-paths",
        action="store_true",
        help="Keep full paths for local troubleshooting. Do not share this output. Secrets remain masked.",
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

    try:
        probe_url: str | None = None
        if args.probe_daemon is True:
            probe_url = (
                args.daemon_url
                if args.daemon_url is not None
                else resolve_daemon_url_from_local_api(home, install_dir=install_dir)
            )
        elif isinstance(args.probe_daemon, str):
            probe_url = args.probe_daemon

        report, exit_code = run_doctor(
            home=home,
            install_dir=install_dir,
            manifest=manifest,
            probe_daemon_url=probe_url,
            daemon_timeout_s=args.daemon_timeout,
            show_local_paths=args.show_local_paths,
        )
    except ConfigError as exc:
        err_msg = redact_obj(str(exc), homes=None if args.show_local_paths else home_pattern(home))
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
