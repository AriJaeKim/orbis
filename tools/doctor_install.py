"""Native executable and Claude registration checks."""
from __future__ import annotations
import os
from pathlib import Path
import re
import shlex
from typing import Any
from .doctor_common import (REQUIRED_BINARIES, MCP_SERVER_NAMES, _PYTHON_EXECUTABLES, redact_text,
    _read_json_file)


def _tokenize_command(cmd: str) -> list[str]:
    """Return the executable and arguments, skipping leading shell assignments."""
    lexer = shlex.shlex(cmd, posix=True)
    lexer.whitespace_split = True
    lexer.commenters = ""
    if os.name == "nt":
        # Keep Windows path separators while checking quotes even inside --arg="...".
        lexer.escape = ""
    try:
        for token in lexer:
            if not re.match(r"[A-Za-z_][A-Za-z0-9_]*=", token):
                return [token, *lexer]
    except ValueError:
        return []
    return []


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
    return bool(tokens) and _token_basename(tokens[0]) in targets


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
    malformed_command = False
    legacy_python_hooks: list[dict[str, str]] = []

    for event_name in sorted(hooks_root.keys(), key=str):
        groups = hooks_root[event_name]
        if not isinstance(groups, list):
            continue
        for group in groups:
            if not isinstance(group, dict):
                continue
            nested = group.get("hooks")
            entries = nested if isinstance(nested, list) else [group]
            for entry in entries:
                if not isinstance(entry, dict):
                    continue
                if entry.get("type", "command" if "command" in entry else None) != "command":
                    continue
                total_hook_count += 1
                cmd = entry.get("command")
                tokens = _tokenize_command(cmd) if isinstance(cmd, str) else []
                if not tokens or not tokens[0].strip():
                    malformed_command = True
                elif _references_binary(tokens, "fw-hook-shim"):
                    rust_hook_count += 1
                elif _is_python_command(tokens):
                    legacy_python_hooks.append(
                        {
                            "event": str(event_name),
                            "command": redact_text(cmd.strip()),
                        }
                    )

    legacy_count = len(legacy_python_hooks)
    if malformed_command:
        status = "fail"
        reason: str | None = "malformed_hook_command"
    elif rust_hook_count == 0:
        status = "fail"
        reason = "no_rust_hooks_found"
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
