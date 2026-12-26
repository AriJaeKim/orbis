"""Shared diagnostic limits, redaction and bounded JSON reads."""
from __future__ import annotations
import json
from pathlib import Path, PurePath, PureWindowsPath
import re
from typing import Any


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

# Errors and commands can contain foreign paths and doubled backslashes.
# A drive can follow a file URL or an extended Windows path prefix. A slash
# inside a URL, or a drive-like suffix of a longer word, isn't a path start.
_DRIVE_START = r"(?<![\w.%~-])"
_PATH_START = r"(?<![\w.%~/\\-])"
_HOME_WORD = r"""(?:[^\s/\\'";:,()\[\]{}]|(?<=\w)'(?=\w))+"""
_STANDARD_HOME = re.compile(
    # Keep a scheme and its slashes together. A colon alone can separate
    # two home paths in PATH, so it cannot simply disqualify the next match.
    rf"(?P<scheme>{_PATH_START}[a-zA-Z][a-zA-Z0-9+.-]+:[/\\]+)|"
    rf"(?:{_DRIVE_START}(?i:[a-z]:[/\\]+users)"
    rf"|{_PATH_START}(?:[/\\]+home|(?i:(?:/mnt/[a-z])?[/\\]+users)))[/\\]+"
    # Only extend an unknown name across spaces before a separator or quote.
    rf"""{_HOME_WORD}(?:(?: +(?!-){_HOME_WORD})+(?=[/\\'"]))?"""
)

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
            r"""(?i)(["']?(?:x[-_])?(?:authorization|api[-_]?key|apikey|access[-_]?token|"""
            r"""refresh[-_]?token|client[-_]?secret|password|passwd|secret|token)["']?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;}\]]+)"""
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


def home_pattern(home: PurePath) -> re.Pattern[str]:
    """Prefer the full configured home, including nonstandard profile locations."""
    windows = PureWindowsPath(home)
    if windows.drive:
        home = windows
    # A UNC share can itself be the profile. Its anchor includes a trailing
    # slash that must remain between the replacement and the rest of the path.
    if home == home.parent and not home.drive.startswith("\\\\"):
        return _STANDARD_HOME
    path = home.as_posix().rstrip("/")
    literal = re.escape(path).replace("/", r"[/\\]{1,2}")
    if isinstance(home, PureWindowsPath) or path.casefold().startswith("/users/"):
        literal = f"(?i:{literal})"
    start = _DRIVE_START if home.drive else _PATH_START
    end = r"""(?=$|[/\\\s'",;:)\]}])"""
    if not home.anchor and len(home.parts) == 1:
        # A single relative name like "pass" can also be a check status.
        end = r"(?=[/\\])"
    return re.compile(rf"{start}{literal}{end}|{_STANDARD_HOME.pattern}")


def redact_obj(obj: Any, *, homes: re.Pattern[str] | None = _STANDARD_HOME) -> Any:
    """Redact a report after checks have finished using the real paths."""
    if isinstance(obj, dict):
        cleaned: dict[str, Any] = {}
        for k, v in obj.items():
            key_str = str(k)
            if _is_sensitive_key(key_str):
                cleaned[key_str] = REDACTED
            else:
                cleaned[key_str] = redact_obj(v, homes=homes)
        return cleaned
    if isinstance(obj, (list, tuple)):
        return [redact_obj(item, homes=homes) for item in obj]
    if isinstance(obj, str):
        text = redact_text(obj)
        return homes.sub(lambda match: match["scheme"] or "~", text) if homes is not None else text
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
