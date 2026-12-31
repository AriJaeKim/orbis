"""Shared diagnostic limits, redaction and bounded JSON reads."""
from __future__ import annotations
import errno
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
# Malformed responses and plain diagnostic text may still contain escapes.
_AFTER_ESCAPED_BOUNDARY = r"(?:(?<=\\[tnrf])|(?<=\\u00(?:09|0[a-dA-D]|2[027]|[aA]0)))"
_JSON_SLASH = r"\\u002[fF]"
_DRIVE_START = rf"(?:(?<![\w.%~-])|{_AFTER_ESCAPED_BOUNDARY}|(?<={_JSON_SLASH}))"
_PATH_START = rf"(?:(?<![\w.%~/\\-])|{_AFTER_ESCAPED_BOUNDARY})"
# A shell apostrophe closes and reopens a quote, even inside an option.
_JSON_BACKSLASH = r"(?:\\\\|\\u005[cC])"
_SHELL_BACKSLASH = rf"(?:{_JSON_BACKSLASH}|\\)"
_JSON_DOUBLE = r'(?:\\"|\\u0022)'
_JSON_INNER_DOUBLE = rf"{_JSON_BACKSLASH}{_JSON_DOUBLE}"
_DOUBLE = rf'(?:{_JSON_DOUBLE}|")'
_APOSTROPHE = r"(?:'|\\u0027)"
_SHELL_APOSTROPHE = rf"{_APOSTROPHE}(?:{_DOUBLE}{_APOSTROPHE}{_DOUBLE}|{_SHELL_BACKSLASH}{_APOSTROPHE}){_APOSTROPHE}"
_POSIX_ESCAPE = rf"{_SHELL_BACKSLASH}(?:{_APOSTROPHE}| )"
_JSON_SEPARATOR = rf"(?:{_JSON_SLASH}|\\u005[cC])"
_FORWARD_SLASH = rf"(?:\\?/|{_JSON_SLASH})"
# Keep the exact spelling of a local file URL, including mixed JSON escapes.
_FILE_AUTHORITY = (
    rf"(?P<file>{_PATH_START}(?i:file:){_FORWARD_SLASH}{{2}}"
    rf"(?:(?i:localhost)(?=(?P<separator>{_FORWARD_SLASH})))?)"
)
_POSIX_START = rf"(?(file)|{_PATH_START})"
# A closing quote and an encoded path separator belong to the surrounding text.
_JSON_CODEPOINT = r"\\u[0-9a-fA-F]{4}"
_JSON_ESCAPE = rf"(?<!\\)(?!{_JSON_SEPARATOR}|\\u002[27](?!\w|{_JSON_CODEPOINT})){_JSON_CODEPOINT}"
# Escaped punctuation belongs to an unquoted name. In a quoted argument
# the opening delimiter determines whether an escaped quote closes it.
_UNQUOTED_ESCAPE = (
    rf"(?(double)(?!))(?(single)(?!))(?:{_JSON_INNER_DOUBLE}|{_SHELL_BACKSLASH}"
    rf"(?:[^\w\s/\\'.-]|(?!{_JSON_SEPARATOR}|\\u002[27]){_JSON_CODEPOINT}))"
)
_ESCAPED_CHAR = rf"(?:{_JSON_ESCAPE}|{_POSIX_ESCAPE}|{_UNQUOTED_ESCAPE})"
_NAME_LETTER = rf"(?:\w|{_JSON_ESCAPE})"
_HOME_CHAR = rf"""(?:[^\s/\\'";:,=|&<>?#*()\[\]{{}}]|(?<=\w)'(?={_NAME_LETTER})|{_SHELL_APOSTROPHE})"""
_RAW_WINDOWS_ROOT = rf"{_DRIVE_START}(?i:[a-z]:\\users\\)"
_WINDOWS_SEPARATOR = rf"(?:{_JSON_SEPARATOR}|[/\\]+)"
_WINDOWS_ROOT = rf"{_DRIVE_START}(?i:[a-z]:{_WINDOWS_SEPARATOR}users{_WINDOWS_SEPARATOR})"
_USERS_ROOT = rf"(?i:(?:mnt{_FORWARD_SLASH}[a-z]{_FORWARD_SLASH})?users)"
_POSIX_ROOT = rf"{_POSIX_START}{_FORWARD_SLASH}(?:{_USERS_ROOT}|home){_FORWARD_SLASH}"
# Outside quotes, a single ampersand separates parameters only in the
# query. A shell operator after the path or fragment starts a new command.
_URL_CHAR = r"""(?:[^\s"'<>|;&?#]|(?<=\w)'(?=\w))"""
_WEB_SCHEME = rf"(?i:https?):{_FORWARD_SLASH}{{2}}"
_URL = (
    rf"(?P<scheme>{_PATH_START}(?:"
    rf'(?<="){_WEB_SCHEME}[^\s"]*(?=")'
    rf"|(?<='){_WEB_SCHEME}(?:[^\s']|(?<=\w)'(?=\w))*(?=')"
    rf"|{_WEB_SCHEME}{_URL_CHAR}*"
    rf"(?:\?(?:{_URL_CHAR}|\?|&(?!&|(?:[a-zA-Z]:)?[/\\]))*)?"
    rf"(?:#(?:{_URL_CHAR}|[?#])*)?"
    r"|[a-zA-Z][a-zA-Z0-9+.-]+://))"
)
# In raw Windows paths keep directories like u2019 intact. A backslash
# escape joining a surname particle to an initial is part of the name.
_PARTICLE_JOINER = r"(?<= [^\W\d_])\\u2019(?=[^\W\d_])"


def _home_component(body: str) -> str:
    # A raw Windows root cannot be JSON. Its \ubeef is a subdirectory.
    # Elsewhere, never backtrack into the middle of an escaped name.
    return (
        rf"(?:{_RAW_WINDOWS_ROOT}(?:{body}|{_PARTICLE_JOINER})+(?!{_PARTICLE_JOINER})"
        rf"|{_WINDOWS_ROOT}(?:{body}|{_JSON_ESCAPE})+(?!{_JSON_ESCAPE})"
        rf"|{_POSIX_ROOT}(?:{body}|{_ESCAPED_CHAR})+(?!{_ESCAPED_CHAR}))"
    )


# Stop before a diagnostic without treating profile labels like "(Work)"
# as errors. A JSON excerpt can escape the closing quote.
_ERRNO_NAMES = "|".join(sorted(errno.errorcode.values()))
# A token like "-m" can take a separate argument. Inside a quoted option,
# PATH entry or parenthesized profile label it is part of the name.
_FLAG = (
    r"(?(value)(?!))(?(key)(?!))(?(list)(?!))(?<!\s)\s+"
    r"""(?:--?\w[\w.-]*(?=$|=|\\?['"]|\\u002[27])"""
    rf"""|(?:-\w|--\w[\w.-]*)(?=\s)(?!(?:[^/\\()\r\n";:]|{_JSON_ESCAPE})*\)))"""
)
_ERROR_SUFFIX = (
    rf"(?<!\s) +(?:missing|not found|permission denied|unavailable|\((?:{_ERRNO_NAMES}|(?:WinError|Errno) \d+)\))"
    rf"""(?=$|\\?["']|\\u002[27]|[.,:;!?=<>|*]|\s*&&|{_FLAG}|\s+[\[(])"""
)
_TEXT_SUFFIX = (
    r"(?<!\s) +(?:(?:failed|can't|cannot|could not|unable to)"
    r"""(?=\s|$|\\?["']|\\u002[27]|[.,:;!?])|(?:reading +)?(?:\.[\w.-]*|scripts?)[/\\])"""
)
_COMMAND_BREAK = rf"&&|{_FLAG}|&(?=[a-zA-Z]:[/\\])"
# Capture the context before trying either the configured or standard home.
# In an unquoted PATH assignment, require a list delimiter beyond any drive.
_OPTION_SPACE = r"(?:[ \t]|\\t|\\u00(?:09|20))"
_VALUE_START = rf"(?:(?<=[=;:])|(?<![\w.-])--?[\w.-]+{_OPTION_SPACE}+)"
# Read the opening quote once for positional paths, "--home=..." and --home "...".
# Only options and PATH entries suppress flag boundaries.
_OPTION_OR_LIST = (
    rf"""(?P<argument>(?P<value>{_VALUE_START}(?:\\?['"]|\\u002[27]))?"""
    r'''(?:(?P<double>(?P<raw_double>(?<=")(?<!\\"))|(?<=\\")|(?<=\\u0022))'''
    r"""|(?P<single>(?<=')|(?<=\\u0027)))(?P<key>[\w.-]+=)?"""
    r"""|(?P<list>(?<![\w.-])(?i:PATH=)(?=[^'"=\r\n]*(?:;|(?<!=[a-zA-Z]):))|(?<=[;:])))"""
)
# In plain shell text \" is an inner quote. In JSON it can end the span,
# unless a separately encoded shell backslash escapes it.
_JSON_SPECIAL = rf"(?:{_JSON_BACKSLASH}|{_JSON_DOUBLE})"
# A raw quote starts a different shell argument and cannot occur in a JSON string.
_JSON_DOUBLE_CHAR = (
    rf"{_JSON_BACKSLASH}(?:{_JSON_SPECIAL}|(?!{_JSON_SPECIAL}))"
    rf'|(?!{_JSON_SPECIAL})[^"\r\n]'
)
_JSON_QUOTED_SPAN = rf"{_JSON_DOUBLE}(?:{_JSON_DOUBLE_CHAR})*{_JSON_DOUBLE}"
# A surname apostrophe or a shell quote escape does not end the span.
_SINGLE_END = rf"(?!{_SHELL_APOSTROPHE}){_APOSTROPHE}(?!{_NAME_LETTER})"
_SINGLE_CHAR = rf"{_SHELL_APOSTROPHE}|(?!{_SHELL_APOSTROPHE}|{_SINGLE_END})[^\r\n]"
_PATH_QUOTED = (
    r'"(?:\\[^\r\n]|[^"\\\r\n])*"'
    rf"|{_JSON_QUOTED_SPAN}"
    rf"|{_APOSTROPHE}(?:{_SINGLE_CHAR})*{_SINGLE_END}"
)
# A lone \" in an unquoted entry is literal, even at the start of the entry.
_PATH_ESCAPE = rf'''(?:{_POSIX_ESCAPE}|{_JSON_INNER_DOUBLE}|(?!{_JSON_QUOTED_SPAN})\\")'''
_PATH_PLAIN = rf"""(?:{_PATH_ESCAPE}|(?!{_DOUBLE}|{_APOSTROPHE}|{_PATH_ESCAPE})[^\s'"=])"""
_PATH_SPANS = re.compile(rf"(?P<quoted>{_PATH_QUOTED})|{_PATH_PLAIN}+")
_PATH_OPEN = re.compile(rf"{_DOUBLE}|{_APOSTROPHE}")
_STRING_OR_PATH = re.compile(r'"(?:[^"\\\r\n]|\\.)*"|(?P<path>(?<![\w.-])(?i:PATH=))')
# The final unquoted entry before a command is a shell argument. Keep any
# preceding entries together, without splitting a Windows drive at its colon.
_PATH_ASSIGNMENT = (
    r"(?P<assignment>(?<![\w.-])(?i:PATH=))"
    rf"(?P<entries>(?:{_PATH_QUOTED}|{_PATH_PLAIN})*(?:;|(?<![;:=][a-zA-Z]):))?"
)
# Only the assignment token contains PATH delimiters. Later arguments can be URLs.
_PATH_COMMAND = rf"(?={_OPTION_SPACE}+[^\s-])"
_DIAGNOSTIC_START = r"(?i:(?<=cannot open )|(?<=failed to open )|(?<=error: )|(?<=missing: ))"

# In quoted arguments, path lists, standalone paths and diagnostics the
# directory boundaries determine the entire name, regardless of spelling.
_SEGMENT_START = rf"(?(argument)|(?(file)|(?P<bare>^|{_DIAGNOSTIC_START})))"
_OPTION_END = r"""(?(double)"|(?(single)'|['"]))"""
_CLOSING_QUOTE = rf"{_OPTION_END}(?!{_NAME_LETTER})"
_ESCAPED_INNER_QUOTE = (
    rf'(?(double)(?:\\u0027|(?(raw_double)\\"|{_JSON_INNER_DOUBLE}))'
    rf'|(?(single){_JSON_DOUBLE}|(?!)))'
)
_SEGMENT_STOP = rf"{_CLOSING_QUOTE}|{_COMMAND_BREAK}|{_ERROR_SUFFIX}|{_TEXT_SUFFIX}"
_SEGMENT_CHAR = (
    rf"{_SHELL_APOSTROPHE}|(?!{_JSON_ESCAPE}){_ESCAPED_INNER_QUOTE}|(?!{_SHELL_APOSTROPHE}|{_SEGMENT_STOP})"
    rf"(?(bare)(?!\s&\s+[a-z.]))[^/\\\r\n:<>|?*;=]"
)
_FULL_HOME = (
    rf"{_SEGMENT_START}{_home_component(_SEGMENT_CHAR)}(?<![\s&])"
    rf"(?=[/\\:;=|<>?*]|\s*&&|{_SEGMENT_STOP}|\Z)"
)
# Outside these contexts a space can start a separate shell argument.
_UNQUOTED_HOME = _home_component(_HOME_CHAR)


def _compile_homes(priority: str = "", fallback: str = "") -> re.Pattern[str]:
    # Exact configured homes win. At ambiguous boundaries try the complete
    # standard directory before falling back to a shorter configured prefix.
    choices = "|".join(filter(None, (priority, rf"(?(assignment)(?!)){_FULL_HOME}", fallback, _UNQUOTED_HOME)))
    return re.compile(
        rf"(?:{_PATH_ASSIGNMENT}|{_OPTION_OR_LIST})?"
        rf"(?:(?(assignment)(?P<quoted>{_PATH_QUOTED})|(?!))|"
        rf"(?:{_FILE_AUTHORITY})?(?:(?(assignment)(?!)){_URL}|{choices})(?(assignment){_PATH_COMMAND}))"
    )


_STANDARD_HOME = _compile_homes()
_USER_ROUTE = re.compile(rf"path:{_FORWARD_SLASH}users{_FORWARD_SLASH}[\w.-]+")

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


def _home_literal(home: PurePath, path: str) -> str:
    """Match literal, shell, URL and JSON spellings without decoding the report."""
    windows = isinstance(home, PureWindowsPath)
    insensitive = windows or re.match(r"(?i)/(?:mnt/[a-z]/)?users/", path) is not None
    parts = []
    for char in path:
        raw = re.escape(char)
        shell_escape = not home.drive and char != "/" and not char.isalnum()
        if char == "/":
            raw = r"[/\\]{1,2}" if windows or not home.anchor else r"\\?/"
        elif shell_escape and char == "\\":
            raw = rf"{_SHELL_BACKSLASH}?{_SHELL_BACKSLASH}"
        elif shell_escape:
            raw = rf"{_SHELL_BACKSLASH}?{raw}"
        if char == "'":
            raw = _SHELL_APOSTROPHE + "|" + raw
        elif char == '"':
            raw = rf'{_JSON_INNER_DOUBLE}|\\{{0,2}}"'
        variants = (char, char.swapcase()) if insensitive and char.isalpha() else (char,)
        if windows and char == "/":
            variants = ("/", "\\")
        encoded = []
        for variant in variants:
            encoded.append("".join(f"%{byte:02X}" for byte in variant.encode("utf-8", "surrogateescape")))
            # JSON can escape ASCII too. Let json.dumps handle surrogate pairs.
            escaped = "".join(rf"\u{ord(c):04x}" if c.isascii() else json.dumps(c)[1:-1] for c in variant)
            # JSON can encode both the shell backslash and the punctuation.
            slashes = rf"{_SHELL_BACKSLASH}?\\" if shell_escape else r"\\{1,2}"
            encoded.append(re.escape(escaped).replace(r"\\", slashes))
        # Hex digits ignore case even when the literal path is case sensitive.
        parts.append(rf"(?:{raw}|(?i:{'|'.join(encoded)}))")
    literal = "".join(parts)
    return f"(?i:{literal})" if insensitive else literal


def home_pattern(home: PurePath) -> re.Pattern[str]:
    """Prefer the full configured home, including nonstandard profile locations."""
    windows = PureWindowsPath(home)
    if windows.drive:
        home = windows
    # A UNC share can itself be the profile. Its anchor includes a trailing
    # slash that must remain between the replacement and the rest of the path.
    if home == home.parent and not home.drive.startswith("\\\\"):
        return _STANDARD_HOME
    path = home.as_posix()
    start = _DRIVE_START if home.drive else _POSIX_START
    unc = re.match(r"(?i)//(?:\?/unc/|(?![?.]/))", path)
    if unc:
        path = path[unc.end():]
        start = (
            r"(?i:[/\\]{2,4}(?:\?[/\\]{1,2}unc[/\\]{1,2})?"
            rf"|(?(file)(?:%3f{_FORWARD_SLASH}unc{_FORWARD_SLASH})?|(?!)))"
        )
    elif not home.anchor:
        start = _PATH_START + r"(?:\.[/\\]{1,2})?"
    path = path.rstrip("/")
    if not path:
        return _STANDARD_HOME
    configured = start + _home_literal(home, path)
    if not home.anchor and len(home.parts) == 1:
        # A single relative name like "pass" can also be a check status.
        configured += r"(?=[/\\])"
    # Resolve a known home before punctuation can absorb a command or error.
    # A shell quote or JSON escape can extend a shorter configured name.
    # Only a raw Windows path can treat a JSON-looking escape as a directory.
    is_windows = isinstance(home, PureWindowsPath)
    # On Windows, Path("/Users/...") has Windows syntax but no drive.
    escape = _JSON_ESCAPE if home.drive else _ESCAPED_CHAR
    raw_windows = ""
    if is_windows:
        raw = re.escape(path.replace("/", "\\"))
        raw_windows = rf"|{start}(?i:{raw})(?={_JSON_ESCAPE})"
    priority = (
        rf"{configured}(?!{_SHELL_APOSTROPHE}|{_ESCAPED_INNER_QUOTE}|{escape})"
        rf"(?=$|[/\\:;=|<>?#*]|{_OPTION_END}(?!{_NAME_LETTER})|&&|{_FLAG}|(?i:%2f|%5c)"
        rf"|{_ERROR_SUFFIX}|{_TEXT_SUFFIX})"
    )
    return _compile_homes(priority, rf"{configured}(?=[\s,&)\]}}]){raw_windows}")


def _redact_quoted_list(quoted: str, homes: re.Pattern[str]) -> str:
    # Reuse the actual option quote at every home after a list delimiter.
    # Let the path matcher identify entries so drive and URL colons stay intact.
    opening = _PATH_OPEN.match(quoted).group()
    prefix = "=" + opening
    value = quoted[len(opening):]
    starts = [0]
    starts.extend(m.start() for m in homes.finditer(value) if m.group("list") == "")
    starts.append(len(value))
    return opening + "".join(
        homes.sub(_home_replacement, prefix + value[a:b])[len(prefix):]
        for a, b in zip(starts, starts[1:])
    )


def _home_replacement(match: re.Match[str]) -> str:
    groups = match.groupdict()
    if groups.get("scheme"):
        return match.group()
    prefix = groups.get("argument") or groups.get("assignment") or ""
    if groups.get("entries"):
        for span in _PATH_SPANS.finditer(groups["entries"]):
            if span["quoted"]:
                prefix += _redact_quoted_list(span.group(), match.re)
            else:
                prefix += match.re.sub(_home_replacement, span.group())
    if groups.get("quoted"):
        return prefix + _redact_quoted_list(groups["quoted"], match.re)
    prefix += groups.get("file") or ""
    return prefix + (groups.get("separator") or "") + "~"


def redact_obj(obj: Any, *, homes: re.Pattern[str] | None = _STANDARD_HOME) -> Any:
    """Redact a report after checks have finished using the real paths."""
    if isinstance(obj, dict):
        cleaned: dict[str, Any] = {}
        for k, v in obj.items():
            key_str = str(k)
            masked_key = redact_obj(key_str, homes=homes)
            cleaned[masked_key] = REDACTED if _is_sensitive_key(key_str) else redact_obj(v, homes=homes)
        return cleaned
    if isinstance(obj, (list, tuple)):
        return [redact_obj(item, homes=homes) for item in obj]
    if isinstance(obj, str):
        text = redact_text(obj)
        if homes is None or _USER_ROUTE.fullmatch(text):
            return text
        # In raw shell text, two literal \" escapes can be in separate
        # arguments. Encode once so they cannot masquerade as JSON delimiters.
        if r'\"' in text and "path=" in text.lower() and any(
            token["path"] for token in _STRING_OR_PATH.finditer(text)
        ):
            encoded = json.dumps(text, ensure_ascii=False)[1:-1]
            masked = homes.sub(_home_replacement, encoded)
            try:
                return json.loads(f'"{masked}"')
            except json.JSONDecodeError:
                # Malformed command fragments can leave a partial escape.
                return REDACTED
        return homes.sub(_home_replacement, text)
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
