"""Agnostic open-source privacy guard for Git-tracked release payload files.

Scans tracked file paths and contents for recognizable credentials, private keys,
hardcoded local user home paths, private/tailnet service URLs, non-example email
addresses, private thread links, and local state files.

Operators or organizations can optionally supply private org/host/name patterns
in a local gitignored JSON file (default ``.fleet-watch/local-privacy-patterns.json``,
or overridden via ``FW_PRIVACY_PATTERNS_FILE``) without committing them to the
public repository.
"""

from dataclasses import dataclass
import hashlib
from ipaddress import ip_address, ip_network
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))
from tools import privacy_bloom_gen as _bloom_mod

LOCAL_PATTERNS_ENV = "FW_PRIVACY_PATTERNS_FILE"
DEFAULT_LOCAL_PATTERNS_PATH = ROOT / ".fleet-watch" / "local-privacy-patterns.json"
DEFAULT_BLOOM_FIXTURE_PATH = ROOT / _bloom_mod.DEFAULT_FIXTURE_REL_PATH
PRIVACY_KEY_ENV = _bloom_mod.ENV_PRIVACY_FILTER_KEY
PRIVACY_KEY_FILE_ENV = _bloom_mod.ENV_PRIVACY_FILTER_KEY_FILE
PRIVACY_BLOOM_FILE_ENV = _bloom_mod.ENV_PRIVACY_BLOOM_FILE
PRIVACY_REQUIRE_BLOOM_ENV = _bloom_mod.ENV_PRIVACY_REQUIRE_BLOOM
_UNSET = object()

UUID = rb"[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}"
PEM_KEY_HEADER = rb"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----"
PEM_PRIVATE_KEY = re.compile(PEM_KEY_HEADER)
# Encrypted PEM keys carry RFC 1421 header lines (Proc-Type:, DEK-Info:) and a blank line
# between the BEGIN marker and the base64 body.
PEM_HEADER_LINES = rb"(?:[A-Za-z][A-Za-z0-9-]*:[^\r\n]*\r?\n)*(?:\r?\n)?"
INLINE_PRIVATE_KEY = re.compile(PEM_KEY_HEADER + rb"\r?\n" + PEM_HEADER_LINES + rb"[A-Za-z0-9+/]{40,}")
RULES = {
    "provider credential": re.compile(
        rb"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{60,}"
        rb"|sk-(?:ant-|proj-)?[A-Za-z0-9_-]{28,}|xox[baprs]-[A-Za-z0-9-]{20,}"
        rb"|(?:AKIA|ASIA)[A-Z0-9]{16}|AIza[A-Za-z0-9_-]{35}"
        rb"|GOCSPX-[A-Za-z0-9_-]{20,}|(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}"
        rb"|whsec_[A-Za-z0-9]{24,}|dp\.(?:st|pt|ct|sa|scim|audit)\.[A-Za-z0-9._-]{20,}"
        rb"|orb_v1\.[0-9a-fA-F]{32,})\b"
    ),
    "webhook URL": re.compile(
        rb"https://(?:hooks\.slack\.com/services/[A-Z0-9]+/[A-Z0-9]+/[A-Za-z0-9]{12,}"
        rb"|(?:[^./]+\.)?discord(?:app)?\.com/api/webhooks/[0-9]+/[A-Za-z0-9_-]{20,})",
        re.I,
    ),
    "ntfy topic": re.compile(rb"https?://ntfy\.sh/[A-Za-z0-9_-]{8,}", re.I),
    "literal secret setting": re.compile(
        rb"""\b(?:api[_-]?key|access[_-]?token|client[_-]?secret|password|ntfy_topic)['"]?\s*[:=]\s*"""
        rb"""['"][A-Za-z0-9_+./=-]{20,}['"]""",
        re.I,
    ),
    # A t3 UUID must not be the tail of a longer hex run; an encoded colon (%3a) ends in
    # hex but still marks a boundary.
    "private thread link": re.compile(
        rb"\b(?:mcp(?::|%3a)(?:launch(?::|%3a)[a-f0-9]{64}|" + UUID
        + rb")|t3-thread://[^\s\"'<>\x60]*?(?:(?<![a-f0-9])|(?<=%3a))" + UUID + rb")\b",
        re.I,
    ),
}
PROSE_SUFFIXES = (b".md",)
WORD = re.compile(rb"[a-z0-9]{4,32}")
HEX_SHA256 = re.compile(r"^[0-9a-f]{64}\Z")

HOME_PATH = re.compile(
    # A POSIX home must start at a filesystem boundary, not inside a URL host or path
    # (https://api.example.com/home/index). WSL mounts (/mnt/c/Users/) stay covered.
    rb"(?:(?i:[a-z]:[/\\]+users[/\\]+)"
    rb"|(?:(?<![\w.%~\x80-\xff-])|(?<=/mnt/[A-Za-z]))/(?:home|Users)/)"
    rb"(?P<user>[A-Za-z0-9_\x80-\xff-]+(?:[. ][A-Za-z0-9_\x80-\xff-]+)*(?=[/\\'\"])"
    rb"|[A-Za-z0-9_\x80-\xff-]+(?:\.[A-Za-z0-9_\x80-\xff-]+)*)"
)
EXAMPLE_HOME_USERS = {b"example", b"example-user"}
# Existing documentation, UI examples and test vectors use these accounts.
# Scope each exception to its source file so the same account is flagged elsewhere.
SYNTHETIC_HOME_USERS = {
    b"desktop/src-tauri/src/contract.rs": {b"alice", b"jane", b"jane doe", b"someone"},
    b"docs/mcp-read-only.md": {b"you"},
    b"gui/settings_jobs.py": {b"ann", b"anna"},
    b"gui/use_jobs.py": {b"demo"},
    b"tests/fixtures/remote_links.json": {b"a"},
    b"tests/gui/test_mcp_setup.py": {b"me", b"o", b"u2018q"},
    b"tests/gui/test_settings.py": {b"ann", b"anna", b"x"},
    b"tests/gui/test_settings_large_text.py": {b"someone"},
    b"tests/hooks/test_guards.py": {b"shared", b"work"},
    b"tests/test_answer.py": {b"x"},
    b"tests/test_collab_mcp.py": {b"x"},
    b"tests/test_daemon_collab.py": {b"x"},
    b"tests/test_gui_quoted_redact.py": {b"fixture"},
    b"tests/test_launcher_quoted_redact.py": {b"fixture person"},
    b"tests/test_redact.py": {b"al", b"alice", b"bob", b"jane doe", b"page", b"public"},
    b"tests/test_setup_quoted_redact.py": {b"fixture person"},
    b"usage-ledger/scripts/usage_meters.py": {b"linuxbrew"},
}
SERVICE_URL = re.compile(
    rb"\b(?:https?|wss?)://(?:[^\s/\"'<>@]+@)?(?P<host>\[[a-f0-9:.]+\]|[\w.-]+)"
    rb"(?::[0-9]+)?(?:[/?#][^\s\"'<>\x60)]*)?",
    re.I,
)
PRIVATE_SUFFIXES = (
    b".internal", b".local", b".lan", b".private", b".corp", b".home.arpa", b".intranet", b".ts.net",
)
PRIVATE_NETWORKS = tuple(ip_network(network) for network in (
    "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16",
    "100.64.0.0/10", "fc00::/7", "fe80::/10",
))
# Literal RFC1918 and tailnet endpoints exercise rejection/redaction or launch selection.
# Each exception binds the complete URL to its tracked file.
SYNTHETIC_SERVICE_URLS = {
    b"android/fw-app/test/com/fleetwatch/app/WebShellTest.java": {b"http://" + b"100.64.0.1:8444"},
    b"tests/test_android_launch_choice.py": {b"http://" + b"pc.tail1234.ts.net"},
    b"tests/test_android_native_feed.py": {
        b"http://" + b"100.64.0.1:7777", b"http://" + b"100.64.0.2:7777",
    },
    b"tests/test_collab_rules.py": {b"http://" + b"10.0.0.1/headroom"},
    b"tests/test_prewake.py": {b"http://" + b"192.168.1.5:3773"},
    b"rust/crates/fw-daemon/src/browser_url_policy/tests.rs": {
        b"http://" + b"169.254.169.254/",
        b"http://" + b"169.254.169.254/latest/meta-data/iam/security-credentials/",
        b"https://" + b"169.254.169.254:8443/",
        b"http://" + b"169.254.170.2/v2/credentials",
        b"http://" + b"169.254.169.253/",
        b"http://" + b"100.100.100.200/latest/meta-data/",
        b"http://" + b"[fd00:ec2::254]/",
        b"http://" + b"[FD00:0EC2:0:0:0:0:0:0254]/",
        b"http://" + b"[::ffff:169.254.169.254]/",
        b"http://" + b"[::ffff:a9fe:a9fe]/",
        b"http://" + b"metadata.google.internal/computeMetadata/v1/",
        b"http://" + b"METADATA.google.internal/",
        b"http://" + b"metadata.google.internal./",
        b"http://" + b"169.254.0.1/",
        b"http://" + b"169.254.255.255:3000/",
        b"http://" + b"[::ffff:169.254.1.1]/",
        b"http://" + b"[fe80::1]/",
        b"http://" + b"[febf:ffff::1]:8080/",
        b"http://" + b"10.0.0.5/",
        b"http://" + b"172.16.4.1:8080/",
        b"http://" + b"192.168.1.10",
        b"http://" + b"100.64.0.1/",
        b"http://" + b"100.100.1.1:8444",
        b"https://" + b"box.tail1234.ts.net/",
        b"http://" + b"[fd7a:115c:a1e0::1]/",
        b"http://" + b"[fd00::254]/",
        b"http://" + b"[::ffff:c0a8:10a]/",
        b"http://" + b"user:pass@169.254.169.254/",
        b"http://" + b"[::ffff:192.168.1.10]/",
    },
    b"rust/crates/fw-daemon/src/http/preview_url_policy_tests.rs": {
        b"http://" + b"169.254.169.254/latest/meta-data/",
        b"http://" + b"[::ffff:169.254.169.254]/",
        b"http://" + b"[fd00:ec2::254]/",
        b"http://" + b"169.254.7.7/",
        b"http://" + b"[fe80::1]/",
        b"http://" + b"192.168.1.10/",
        b"http://" + b"100.100.1.1:8444/",
    },
}
EMAIL_ADDRESS = re.compile(
    rb"(?<![A-Za-z0-9._%+-])(?P<local>[A-Za-z0-9._%+-]+)@(?P<domain>(?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})\b"
)
# RFC 2606 / RFC 6761 reserved example/test domains, GitHub noreply, and bundled demo domain.
ALLOWED_EMAIL_DOMAINS = frozenset((
    b"example.com",
    b"example.org",
    b"example.net",
    b"users.noreply.github.com",
    b"fleet-watch.team",
))
ALLOWED_EMAIL_DOMAIN_SUFFIXES = (
    b".example.com",
    b".example.org",
    b".example.net",
    b".example",
    b".test",
    b".invalid",
    b".localhost",
    b".users.noreply.github.com",
)
ALLOWED_EXACT_EMAILS = frozenset((
    b"git@github.com",
))
# Redaction and parser unit-test vectors that intentionally use non-RFC2606 synthetic addresses.
# Split literals at "@" so this file does not match itself.
SYNTHETIC_EMAILS = {
    b"desktop/src/components/onboarding/cohortBundle.test.ts": {
        b"jane.doe" + b"@corp.co.uk", b"a" + b"@b.io",
    },
    b"rust/crates/fw-core/src/tailnet_dispatch.rs": {b"x" + b"@y.ts.net"},
    b"tests/fixtures/remote_links.json": {
        b"sample-user" + b"@pc.tail1234.ts.net", b"user" + b"@remotedesktop.google.com",
    },
    b"tests/test_android_linkcheck.py": {b"user" + b"@pc.tail1234.ts.net"},
    b"tests/test_coach_trace_sanitizer.py": {b"pw" + b"@db.internal"},
    b"tests/test_email_regex_redos.py": {
        b"a" + b"@b.co", b"angle" + b"@example.dev", b"first.last" + b"@x.com.second",
        b"jane+filter" + b"@example.co.uk", b"paren" + b"@example.io",
    },
}
KEY_CONTAINERS = (b".pfx", b".p12", b".jks", b".keystore")
KEY_FILE_SUFFIXES = (b".key",)
# OpenSSH default private key names; the matching public key ends in .pub.
SSH_PRIVATE_KEY_NAME = re.compile(rb"id_(?:rsa|dsa|ecdsa|ed25519)(?:[._-][a-z0-9._-]*)?")
STATE_DIRS = {b".collab", b".state", b".fleet-watch", b"backups"}
STATE_NAMES = {b"state.json", b"status.json", b"server-runtime.json"}
# The bundled GUI demo contains generated status data. Its contents still run through findings().
SYNTHETIC_STATE_PATHS = {b"gui/fixtures/demo/status.json"}
INSTALL_STATE = re.compile(
    rb"usage-ledger/(?:daemon/.+|(?:config\.json|readings\.csv)(?:\..*)?|local\.md)\Z",
    re.I,
)
@dataclass(frozen=True)
class LocalPatternRule:
    label: str
    pattern: re.Pattern
    skip_prose: bool = False


@dataclass(frozen=True)
class LocalPrivacyRules:
    patterns: tuple[LocalPatternRule, ...] = ()
    word_digests: frozenset[str] = frozenset()


EMPTY_LOCAL_RULES = LocalPrivacyRules()


def _parse_local_patterns_payload(raw, source_label):
    if not isinstance(raw, dict):
        raise ValueError(f"{source_label}: expected a JSON object")

    rules = []

    literals = raw.get("literals", ())
    if not isinstance(literals, list):
        raise ValueError(f"{source_label}: 'literals' must be a list of strings")
    for item in literals:
        if not isinstance(item, str) or not item.strip():
            raise ValueError(f"{source_label}: each entry in 'literals' must be a non-empty string")
        rules.append(LocalPatternRule(
            label="local private literal",
            pattern=re.compile(re.escape(item.encode("utf-8")), re.I),
            skip_prose=False,
        ))

    patterns = raw.get("patterns", ())
    if not isinstance(patterns, list):
        raise ValueError(f"{source_label}: 'patterns' must be a list")
    for entry in patterns:
        if isinstance(entry, str):
            regex_text, label, case_sensitive, skip_prose = entry, "local privacy pattern", False, False
        elif isinstance(entry, dict):
            regex_text = entry.get("regex")
            label = entry.get("label", "local privacy pattern")
            case_sensitive = entry.get("case_sensitive", False)
            skip_prose = entry.get("skip_prose", False)
            if not isinstance(label, str) or not label.strip():
                raise ValueError(f"{source_label}: pattern 'label' must be a non-empty string")
            if not isinstance(case_sensitive, bool) or not isinstance(skip_prose, bool):
                raise ValueError(f"{source_label}: 'case_sensitive' and 'skip_prose' must be booleans")
        else:
            raise ValueError(f"{source_label}: each entry in 'patterns' must be a string or object")
        if not isinstance(regex_text, str) or not regex_text:
            raise ValueError(f"{source_label}: pattern 'regex' must be a non-empty string")
        flags = 0 if case_sensitive else re.I
        try:
            compiled = re.compile(regex_text.encode("utf-8"), flags)
        except re.error as exc:
            raise ValueError(f"{source_label}: invalid regex {regex_text!r}: {exc}") from exc
        rules.append(LocalPatternRule(label=label.strip(), pattern=compiled, skip_prose=skip_prose))

    digests_raw = raw.get("word_digests", ())
    if not isinstance(digests_raw, list):
        raise ValueError(f"{source_label}: 'word_digests' must be a list of SHA-256 hex strings")
    digests = set()
    for digest in digests_raw:
        if not isinstance(digest, str) or not HEX_SHA256.fullmatch(digest.lower()):
            raise ValueError(f"{source_label}: invalid SHA-256 digest in 'word_digests': {digest!r}")
        digests.add(digest.lower())

    return LocalPrivacyRules(patterns=tuple(rules), word_digests=frozenset(digests))


def load_local_patterns(path=None, *, environ=None):
    """Load optional operator-defined privacy patterns from a local gitignored JSON file.

    Resolution order:
    1. Explicit ``path`` argument (must exist when provided).
    2. ``FW_PRIVACY_PATTERNS_FILE`` environment variable (must exist when set and non-empty).
    3. ``<repo>/.fleet-watch/local-privacy-patterns.json`` if present; otherwise empty rules.
    """
    env = os.environ if environ is None else environ
    explicit = path is not None
    if path is None:
        env_value = env.get(LOCAL_PATTERNS_ENV, "").strip()
        if env_value:
            explicit = True
            target = Path(env_value)
        else:
            target = DEFAULT_LOCAL_PATTERNS_PATH
    else:
        target = Path(path)

    if not target.is_file():
        if explicit:
            raise FileNotFoundError(f"Configured privacy patterns file not found: {target}")
        return EMPTY_LOCAL_RULES

    try:
        raw = json.loads(target.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"Failed to read privacy patterns file {target}: {exc}") from exc
    return _parse_local_patterns_payload(raw, str(target))


def load_bloom_scanner(bloom_path=None, *, environ=None):
    """Load the keyed-MAC Bloom privacy scanner if a key is configured.

    - Validates the committed fixture whenever it exists (or when explicitly required).
    - When `ORBIS_PRIVACY_FILTER_KEY` / key file is present, returns `(filter, key_bytes)`.
    - When key is absent and `FW_PRIVACY_REQUIRE_BLOOM=1`, fails closed with RuntimeError.
    - When key is absent and not required (e.g. public fork PRs), returns None cleanly.
    """
    env = os.environ if environ is None else environ
    require_bloom = _bloom_mod.require_bloom_enabled(environ=env)
    explicit = bloom_path is not None
    if bloom_path is None:
        env_bloom = env.get(PRIVACY_BLOOM_FILE_ENV, "").strip()
        if env_bloom:
            explicit = True
            target = Path(env_bloom)
        else:
            target = DEFAULT_BLOOM_FIXTURE_PATH
    else:
        target = Path(bloom_path)

    key = _bloom_mod.load_key_from_env(environ=env)
    if not target.is_file():
        if explicit or require_bloom or key is not None:
            raise FileNotFoundError(f"Configured privacy bloom fixture not found: {target}")
        return None

    bloom = _bloom_mod.KeyedBloomFilter.from_file(target)
    if key is None:
        if require_bloom:
            raise RuntimeError(
                f"{PRIVACY_REQUIRE_BLOOM_ENV} is set, but {PRIVACY_KEY_ENV} / key file is missing"
            )
        return None
    bloom.validate_for_key(key, require_non_empty=require_bloom)
    return (bloom, key)


def word_digest_match(data, digests):
    """True when any word in data (letters/digits, any case) hashes to a digest in digests."""
    if not digests:
        return False
    return any(hashlib.sha256(word).hexdigest() in digests for word in set(WORD.findall(data.lower())))


def private_service_host(host):
    host = host.lower().rstrip(b".")
    if host.endswith(PRIVATE_SUFFIXES):
        return True
    try:
        address = ip_address(host.strip(b"[]").decode("ascii"))
    except ValueError:
        return False
    # Loopback is used by the bundled local services and is portable across installs.
    address = getattr(address, "ipv4_mapped", None) or address
    return any(address in network for network in PRIVATE_NETWORKS)


def is_allowed_email(email_bytes, domain_bytes, path=None):
    lower_email = email_bytes.lower()
    if lower_email in ALLOWED_EXACT_EMAILS:
        return True
    if lower_email in SYNTHETIC_EMAILS.get(path, ()):
        return True
    lower_domain = domain_bytes.lower().rstrip(b".")
    return lower_domain in ALLOWED_EMAIL_DOMAINS or lower_domain.endswith(ALLOWED_EMAIL_DOMAIN_SUFFIXES)


def tracked_path_findings(name):
    parts = name.lower().split(b"/")
    if any(part.startswith(b".env") for part in parts[:-1]) or (
        parts[-1].startswith(b".env") and name.rsplit(b"/", 1)[-1] != b".env.example"
    ):
        yield "environment file"
    if parts[-1].endswith(KEY_CONTAINERS):
        yield "private key container"
    if parts[-1].endswith(KEY_FILE_SUFFIXES) or (
        SSH_PRIVATE_KEY_NAME.fullmatch(parts[-1]) and not parts[-1].endswith(b".pub")
    ):
        yield "private key file"
    if name not in SYNTHETIC_STATE_PATHS and (
        STATE_DIRS.intersection(parts) or parts[-1] in STATE_NAMES or INSTALL_STATE.fullmatch(name)
    ):
        yield "local state file"


def findings(data, path=None, *, local_rules=None, bloom_scanner=_UNSET):
    if local_rules is None:
        local_rules = load_local_patterns()
    if bloom_scanner is _UNSET:
        bloom_scanner = load_bloom_scanner()

    for name, pattern in RULES.items():
        if pattern.search(data):
            yield name

    is_text = b"\0" not in data
    is_prose = (path or b"").lower().endswith(PROSE_SUFFIXES)
    if is_text and local_rules.patterns:
        emitted_labels = set()
        for rule in local_rules.patterns:
            if rule.skip_prose and is_prose:
                continue
            if rule.label not in emitted_labels and rule.pattern.search(data):
                emitted_labels.add(rule.label)
                yield rule.label
    if is_text and local_rules.word_digests and word_digest_match(data, local_rules.word_digests):
        yield "local private word"
    if is_text and bloom_scanner is not None:
        bloom, key = bloom_scanner
        rel_path = path.decode("utf-8", errors="ignore") if path else None
        if bloom.matches_data(key, data, rel_path=rel_path):
            yield "local keyed privacy filter match (bloom_v1)"

    allowed_users = EXAMPLE_HOME_USERS | SYNTHETIC_HOME_USERS.get(path, set())
    if any(match["user"].lower() not in allowed_users for match in HOME_PATH.finditer(data)):
        yield "private user home"

    key_pattern = PEM_PRIVATE_KEY if path and path.lower().endswith(b".pem") else INLINE_PRIVATE_KEY
    if key_pattern.search(data):
        yield "private key"

    allowed_urls = SYNTHETIC_SERVICE_URLS.get(path, ())
    url_spans = []
    private_url_found = False
    for match in SERVICE_URL.finditer(data):
        url_spans.append((match.start(), match.end()))
        if not private_url_found and match[0] not in allowed_urls and private_service_host(match["host"]):
            private_url_found = True
            yield "private service URL"

    if is_text and b"@" in data:
        for match in EMAIL_ADDRESS.finditer(data):
            start, end = match.start(), match.end()
            # Skip URL userinfo (https://user:pass@host) already evaluated under SERVICE_URL.
            if any(u_start <= start and end <= u_end for u_start, u_end in url_spans):
                continue
            # Skip escaped newline/tab/CR followed by a decorator (@pkg.decorator) in string literals.
            if start >= 1 and data[start - 1 : start] == b"\\" and match["local"] in (b"n", b"r", b"t"):
                continue
            # Skip HiDPI/retina asset suffixes like 128x128@2x.png or icon@3x.webp.
            if re.fullmatch(rb"[1-4]x\.(?:png|jpe?g|webp|svg|ico|icns)", match["domain"].lower()):
                continue
            if not is_allowed_email(match[0], match["domain"], path):
                yield "private email address"
                break


class ReleasePayloadPrivacyGuard(unittest.TestCase):
    def test_tracked_paths_and_contents(self):
        if not (ROOT / ".git").exists():
            self.skipTest("Git index unavailable in an exported source snapshot")
        local_rules = load_local_patterns()
        bloom_scanner = load_bloom_scanner()
        paths = subprocess.check_output(("git", "ls-files", "-z"), cwd=ROOT).split(b"\0")
        problems = []
        for name in filter(None, paths):
            path = ROOT / name.decode("utf-8")
            path_tags = (
                set(findings(name, local_rules=local_rules, bloom_scanner=bloom_scanner))
                | set(tracked_path_findings(name))
            )
            tags = path_tags.copy()
            # Check symlink targets as text and avoid reading outside the checkout.
            if path.is_symlink():
                data = str(path.readlink()).encode("utf-8")
            elif path.is_file():
                data = path.read_bytes()
            else:
                data = b""
            tags.update(findings(data, name, local_rules=local_rules, bloom_scanner=bloom_scanner))
            if data.startswith((b"\xff\xfe", b"\xfe\xff")):
                tags.update(
                    findings(
                        data.decode("utf-16", errors="replace").encode("utf-8"),
                        name,
                        local_rules=local_rules,
                        bloom_scanner=bloom_scanner,
                    )
                )
            if tags:
                # A filename can itself contain private data. Never echo a matched value.
                label = "<redacted path>" if path_tags else name.decode("utf-8")
                problems.append(f"{label}: {', '.join(sorted(tags))}")
        self.assertFalse(problems, "Privacy guard findings:\n" + "\n".join(problems))

    def test_matches_synthetic_examples(self):
        uuid = b"11111111-2222-4333-8444-555555555555"
        examples = (
            (rb"C:\Users" + rb"\membername", "private user home"),
            (b"https://ntfy.sh/" + b"example-topic", "ntfy topic"),
            (b"api_key = '" + b"synthetic-key-value-1234'", "literal secret setting"),
            (b"ghp_" + b"X" * 36, "provider credential"),
            (b"mcp:launch:" + b"a" * 64, "private thread link"),
            (b"mcp:" + uuid, "private thread link"),
            (b"run:thread:mcp%3A" + uuid + b":ordinal:2", "private thread link"),
            (b"t3-thread://v2/" + uuid + b"/fixture", "private thread link"),
            (b"t3-thread://" + uuid.upper(), "private thread link"),
            (b"t3-thread://v2/mcp%3A" + uuid, "private thread link"),
            (b"t3-thread://local%3a" + uuid, "private thread link"),
            (b"t3-thread://local%3A" + uuid + b"/fixture", "private thread link"),
            (b'"/home/' + b'member"', "private user home"),
            (b"home: /home/" + b"member/app", "private user home"),
            (b'{"cwd": "/Users/' + b'member/app"}', "private user home"),
            (b"file:///home/" + b"member/x", "private user home"),
            (b"/mnt/c/Users/" + b"member/x", "private user home"),
            (b"/Users/" + b"member.name", "private user home"),
            (b"/home/" + b"member-name", "private user home"),
            (rb"D:\\Users\\" + rb"example operator\\data", "private user home"),
            (b'"/Users/' + b'example operator"', "private user home"),
            (b"/Users/" + "exämple".encode("utf-8"), "private user home"),
            (b"C:/Users/" + b"alice/x", "private user home"),
            (b"https://deploy." + b"internal:8443/api", "private service URL"),
            (b"https://desk.synthetic." + b"ts.net", "private service URL"),
            (b"wss://10.23." + b"2.3/events", "private service URL"),
            (b"http://100.64." + b"0.12:8080/health", "private service URL"),
            (b"http://[fd12:" + b":1]:8080", "private service URL"),
            (b"contact: operator" + b"@private-org.co", "private email address"),
        )
        for data, expected in examples:
            with self.subTest(rule=expected):
                self.assertIn(expected, findings(data, local_rules=EMPTY_LOCAL_RULES))

    def test_example_homes_and_thread_placeholders(self):
        for data in (
            b"/Users/example",
            b"/home/example",
            rb"C:\Users\example",
            b"C:/Users/example",
            b"t3-thread://v2/ENVIRONMENT_ID/THREAD_ID",
        ):
            self.assertEqual(list(findings(data, local_rules=EMPTY_LOCAL_RULES)), [])

        sample = b"/home/" + b"alice"
        self.assertEqual(list(findings(sample, b"tests/test_redact.py", local_rules=EMPTY_LOCAL_RULES)), [])
        self.assertIn("private user home", findings(sample, b"tests/another.py", local_rules=EMPTY_LOCAL_RULES))
        self.assertIn(
            "private user home",
            findings(sample + b".operator", b"tests/test_redact.py", local_rules=EMPTY_LOCAL_RULES),
        )

    def test_email_detection_and_allowed_oss_examples(self):
        for allowed in (
            b"alice@example.com",
            b"ops@sub.example.org",
            b"fixture@example.invalid",
            b"dev@service.example.test",
            b"12345+octocat@users.noreply.github.com",
            b"git@github.com",
            b"https://user:pass@api.openai.com/v1",
            b"import functools\\n@functools.cache",
        ):
            with self.subTest(allowed=allowed):
                self.assertNotIn("private email address", findings(allowed, local_rules=EMPTY_LOCAL_RULES))

        for leaked in (
            b"owner" + b"@acme-corp.com",
            b"first.last" + b"@gmail.com",
            b"alerts" + b"@company.io",
        ):
            with self.subTest(leaked=leaked):
                self.assertIn("private email address", findings(leaked, local_rules=EMPTY_LOCAL_RULES))

        scoped = b"jane.doe" + b"@corp.co.uk"
        self.assertNotIn(
            "private email address",
            findings(scoped, b"desktop/src/components/onboarding/cohortBundle.test.ts", local_rules=EMPTY_LOCAL_RULES),
        )
        self.assertIn(
            "private email address",
            findings(scoped, b"docs/notes.md", local_rules=EMPTY_LOCAL_RULES),
        )

    def test_local_pattern_file_loader_and_matching(self):
        sample_word = b"synthfolder"
        sample_digest = hashlib.sha256(sample_word).hexdigest()
        payload = {
            "literals": ["SynthCorpHost"],
            "patterns": [
                {"label": "local internal code", "regex": r"(?<![A-Za-z])ACME(?![A-Za-z])", "skip_prose": True},
                {"label": "local secret host", "regex": r"secret-node-[0-9]+", "case_sensitive": True},
            ],
            "word_digests": [sample_digest],
        }
        with tempfile.TemporaryDirectory() as tmp:
            cfg = Path(tmp) / "local-privacy-patterns.json"
            cfg.write_text(json.dumps(payload), encoding="utf-8")

            # Load by explicit path and by FW_PRIVACY_PATTERNS_FILE env var.
            rules_from_path = load_local_patterns(cfg)
            rules_from_env = load_local_patterns(environ={LOCAL_PATTERNS_ENV: str(cfg)})
            self.assertEqual(len(rules_from_path.patterns), 3)
            self.assertEqual(rules_from_path.word_digests, frozenset((sample_digest,)))
            self.assertEqual(len(rules_from_env.patterns), 3)

            # Literals match case-insensitively across prose and code.
            self.assertIn("local private literal", findings(b"host=synthcorphost", b"docs/a.md", local_rules=rules_from_path))

            # skip_prose=True matches code/config but exempts .md prose.
            self.assertIn("local internal code", findings(b"ACME_API_URL", b"tools/x.py", local_rules=rules_from_path))
            self.assertNotIn("local internal code", findings(b"ACME", b"docs/notes.md", local_rules=rules_from_path))
            self.assertNotIn("local internal code", findings(b"ACMEX", b"tools/x.py", local_rules=rules_from_path))

            # case_sensitive=True enforces exact case.
            self.assertIn("local secret host", findings(b"secret-node-7", b"docs/a.md", local_rules=rules_from_path))
            self.assertNotIn("local secret host", findings(b"SECRET-NODE-7", b"docs/a.md", local_rules=rules_from_path))

            # word_digests match whole words case-insensitively without substring false positives.
            for hit in (b"SynthFolder", b"C:/x/SYNTHFOLDER/doc.md", b'("synthfolder", ".git")'):
                self.assertIn("local private word", findings(hit, b"docs/x.md", local_rules=rules_from_path))
            for miss in (b"synthfolders", b"xsynthfolder", b"other words"):
                self.assertNotIn("local private word", findings(miss, b"docs/x.md", local_rules=rules_from_path))

            # Env var resolution inside findings() when local_rules is omitted.
            with patch.dict(os.environ, {LOCAL_PATTERNS_ENV: str(cfg)}, clear=False):
                self.assertIn("local private literal", findings(b"SynthCorpHost", b"tools/x.py"))

    def test_local_pattern_file_missing_and_invalid_cases(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = Path(tmp) / "does-not-exist.json"
            with self.assertRaises(FileNotFoundError):
                load_local_patterns(missing)
            with self.assertRaises(FileNotFoundError):
                load_local_patterns(environ={LOCAL_PATTERNS_ENV: str(missing)})

            # Default path absent returns empty rules cleanly.
            with patch.object(sys.modules[__name__], "DEFAULT_LOCAL_PATTERNS_PATH", missing):
                self.assertEqual(load_local_patterns(environ={}), EMPTY_LOCAL_RULES)

            bad_json = Path(tmp) / "bad.json"
            bad_json.write_text("{not valid json", encoding="utf-8")
            with self.assertRaises(ValueError):
                load_local_patterns(bad_json)

            bad_regex = Path(tmp) / "bad-regex.json"
            bad_regex.write_text(json.dumps({"patterns": ["[unclosed"]}), encoding="utf-8")
            with self.assertRaises(ValueError):
                load_local_patterns(bad_regex)

            bad_digest = Path(tmp) / "bad-digest.json"
            bad_digest.write_text(json.dumps({"word_digests": ["not-a-sha256"]}), encoding="utf-8")
            with self.assertRaises(ValueError):
                load_local_patterns(bad_digest)


    def test_thread_link_rejects_uuid_inside_longer_hex(self):
        uuid = b"11111111-2222-4333-8444-555555555555"
        for data in (
            b"t3-thread://ab" + uuid,
            b"t3-thread://local%3aff" + uuid,
            b"t3-thread://local%3a" + uuid + b"ab",
            b"t3-thread://local%3a" + b"f" + uuid,
        ):
            with self.subTest(data=data):
                self.assertNotIn("private thread link", findings(data, local_rules=EMPTY_LOCAL_RULES))

    def test_url_paths_are_not_user_homes(self):
        for data in (
            b"https://api.example.com/home/index",
            b"https://example.com/Users/profile",
            b"https://example.com:8080/home/index",
            b"https://example.com/api/home/x",
            b"/srv/home/" + b"share",
            b"route = '/app/Users/list'",
        ):
            with self.subTest(data=data):
                self.assertNotIn("private user home", findings(data, local_rules=EMPTY_LOCAL_RULES))

    def test_service_fixture_exceptions_are_path_and_url_specific(self):
        for path, urls in SYNTHETIC_SERVICE_URLS.items():
            for url in urls:
                with self.subTest(path=path):
                    self.assertNotIn("private service URL", findings(url, path, local_rules=EMPTY_LOCAL_RULES))
                    self.assertIn("private service URL", findings(url, b"tests/another.py", local_rules=EMPTY_LOCAL_RULES))
                    self.assertIn("private service URL", findings(url + b"/extra", path, local_rules=EMPTY_LOCAL_RULES))
                    self.assertIn("private service URL", findings(url + b"?token=fixture", path, local_rules=EMPTY_LOCAL_RULES))
        for url in (
            b"http://127.0.0.1:8080",
            b"https://203.0.113.8",
            b"https://example.com",
            b"https://service.example.org",
        ):
            with self.subTest(url=url):
                self.assertNotIn("private service URL", findings(url, local_rules=EMPTY_LOCAL_RULES))

    def test_tracked_environment_and_state_paths(self):
        for path, rule in (
            (b".env", "environment file"),
            (b"nested/.ENV.production", "environment file"),
            (b".envrc", "environment file"),
            (b".environment", "environment file"),
            (b".env.example.local", "environment file"),
            (b".env.example/actual", "environment file"),
            (b"tool/.env/local", "environment file"),
            (b"agent-collab/.state/watermark.json", "local state file"),
            (b"usage-ledger/daemon/status.json", "local state file"),
            (b"usage-ledger/config.json.previous", "local state file"),
            (b"usage-ledger/readings.csv.1", "local state file"),
            (b".fleet-watch/runner.json", "local state file"),
            (b".fleet-watch/local-privacy-patterns.json", "local state file"),
            (b"server-runtime.json", "local state file"),
            (b"another-fixture/status.json", "local state file"),
        ):
            with self.subTest(path=path):
                self.assertIn(rule, tracked_path_findings(path))
        for path in (
            b"usage-ledger/config.example.json",
            b"gui/fixtures/demo/runs.demo.jsonl",
            b"gui/fixtures/demo/status.json",
            b"tools/state.py",
            b"docs/env.md",
            b".env.example",
            b"nested/.env.example",
        ):
            with self.subTest(path=path):
                self.assertEqual(list(tracked_path_findings(path)), [])

    def test_key_containers_and_pem_material(self):
        for path in (b"signing.PFX", b"nested/client.p12", b"release.jks", b"android/debug.keystore"):
            with self.subTest(path=path):
                self.assertIn("private key container", tracked_path_findings(path))

        path = b"nested/server.PEM"
        for key_type in (b"", b"RSA ", b"OPENSSH ", b"ENCRYPTED "):
            with self.subTest(key_type=key_type):
                marker = b"-----BEGIN " + key_type + b"PRIVATE KEY-----"
                self.assertIn("private key", findings(marker + b"\nshort\n", path, local_rules=EMPTY_LOCAL_RULES))
                self.assertIn("private key", findings(marker + b"\n" + b"A" * 40, b"notes.txt", local_rules=EMPTY_LOCAL_RULES))
        self.assertEqual(list(tracked_path_findings(path)), [])
        self.assertEqual(list(findings(b"-----BEGIN CERTIFICATE-----\n" + b"A" * 40, path, local_rules=EMPTY_LOCAL_RULES)), [])

    def test_encrypted_pem_headers_and_key_filenames(self):
        marker = b"-----BEGIN RSA " + b"PRIVATE KEY-----"
        for newline in (b"\n", b"\r\n"):
            with self.subTest(newline=newline):
                body = newline.join((
                    marker,
                    b"Proc-Type: 4,ENCRYPTED",
                    b"DEK-Info: AES-128-CBC,00112233445566778899AABBCCDDEEFF",
                    b"",
                    b"A" * 64,
                ))
                self.assertIn("private key", findings(body, b"notes.txt", local_rules=EMPTY_LOCAL_RULES))
        short = marker + b"\nProc-Type: 4,ENCRYPTED\n\nshort"
        self.assertNotIn("private key", findings(short, b"notes.txt", local_rules=EMPTY_LOCAL_RULES))

        for path in (
            b"server.key",
            b"nested/TLS.KEY",
            b"id_rsa",
            b"home/.ssh/id_ed25519",
            b"id_ecdsa",
            b"id_dsa",
            b"id_rsa.old",
            b"id_ed25519_work",
        ):
            with self.subTest(path=path):
                self.assertIn("private key file", tracked_path_findings(path))
        for path in (
            b"id_rsa.pub",
            b"id_ed25519_work.pub",
            b"keys.py",
            b"api.keyring",
            b"monkey",
            b"docs/key.md",
            b"valid_rsa",
            b"id_rsax",
        ):
            with self.subTest(path=path):
                self.assertEqual(list(tracked_path_findings(path)), [])

    def test_committed_bloom_fixture_schema_and_size(self):
        self.assertTrue(DEFAULT_BLOOM_FIXTURE_PATH.is_file(), "oss_privacy_bloom.json missing")
        raw = DEFAULT_BLOOM_FIXTURE_PATH.read_bytes()
        self.assertLessEqual(len(raw), _bloom_mod.MAX_FIXTURE_BYTES)
        bloom = _bloom_mod.KeyedBloomFilter.from_json_bytes(raw)
        self.assertEqual(bloom.m_bits, _bloom_mod.DEFAULT_M_BITS)
        self.assertEqual(bloom.k_hashes, _bloom_mod.DEFAULT_K_HASHES)
        self.assertEqual(len(bloom.bits), _bloom_mod.DEFAULT_M_BITS // 8)

    def test_keyed_bloom_gen_and_privacy_guard_enforcement(self):
        sample_terms = [
            "synth_user_91",
            "DESKTOP-9X4K2M1",
            "PrivateVaultDir",
            "jane.synth@corp-priv.example",
        ]
        key_hex = "42" * 32
        wrong_key_hex = "99" * 32
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            spec_path = tmp_dir / "local-privacy-patterns.json"
            key_path = tmp_dir / "privacy_filter.key"
            bloom_path = tmp_dir / "oss_privacy_bloom.json"
            empty_bloom_path = tmp_dir / "empty_bloom.json"
            spec_path.write_text(
                json.dumps({
                    "tokens": sample_terms,
                    "allowlist": [{"path": "docs/allowed.md", "token": "PrivateVaultDir"}],
                }),
                encoding="utf-8",
            )
            # --generate-key refuses overwrite unless --force is given.
            self.assertEqual(_bloom_mod.main(["--generate-key", str(key_path)]), 0)
            with self.assertRaises(FileExistsError):
                _bloom_mod.main(["--generate-key", str(key_path)])
            self.assertEqual(_bloom_mod.main(["--generate-key", str(key_path), "--force"]), 0)
            key_path.write_text(key_hex + "\n", encoding="utf-8")

            # Reject non-extractable token and invalid base64 key characters.
            with self.assertRaises(ValueError):
                _bloom_mod.generate_filter(key=bytes.fromhex(key_hex), tokens=["bad/path"])
            with self.assertRaises(ValueError):
                _bloom_mod.parse_filter_key("Q" * 43 + "!!!")

            self.assertEqual(_bloom_mod.main(["--empty", "--out", str(empty_bloom_path)]), 0)
            self.assertEqual(
                _bloom_mod.main(["--in", str(spec_path), "--key", str(key_path), "--out", str(bloom_path)]), 0
            )
            raw_bytes = bloom_path.read_bytes()
            self.assertLessEqual(len(raw_bytes), _bloom_mod.MAX_FIXTURE_BYTES)
            lower_raw = raw_bytes.lower()
            bloom_obj = _bloom_mod.KeyedBloomFilter.from_json_bytes(raw_bytes)
            self.assertIsNotNone(bloom_obj.key_check_mac)
            lower_bits = bytes(bloom_obj.bits).lower()
            for token in sample_terms:
                needle = token.lower().encode("utf-8")
                self.assertNotIn(needle, lower_raw, f"plaintext leaked in fixture JSON: {token}")
                self.assertNotIn(needle, lower_bits, f"plaintext leaked in fixture bitset: {token}")

            scanner = load_bloom_scanner(
                bloom_path,
                environ={PRIVACY_KEY_ENV: key_hex, PRIVACY_REQUIRE_BLOOM_ENV: "1"},
            )
            self.assertIsNotNone(scanner)
            for sample in (
                b"user = env-synth_user_91",
                b"host = 'prefix_DESKTOP-9X4K2M1'",
                b"dir = /mnt/d/PrivateVaultDir/notes.md",
                b"contact: jane.synth@corp-priv.example",
            ):
                with self.subTest(sample=sample):
                    self.assertIn(
                        "local keyed privacy filter match (bloom_v1)",
                        findings(sample, b"src/app.py", local_rules=EMPTY_LOCAL_RULES, bloom_scanner=scanner),
                    )

            # Keyed per-file allowlist suppresses only exact (path, token).
            self.assertNotIn(
                "local keyed privacy filter match (bloom_v1)",
                findings(b"ref: PrivateVaultDir", b"docs/allowed.md", local_rules=EMPTY_LOCAL_RULES, bloom_scanner=scanner),
            )
            self.assertIn(
                "local keyed privacy filter match (bloom_v1)",
                findings(b"ref: PrivateVaultDir", b"docs/other.md", local_rules=EMPTY_LOCAL_RULES, bloom_scanner=scanner),
            )

            # Wrong key fails closed via key_check_mac, and FW_PRIVACY_REQUIRE_BLOOM=1 rejects all-zero bitsets.
            with self.assertRaises(ValueError):
                load_bloom_scanner(bloom_path, environ={PRIVACY_KEY_ENV: wrong_key_hex})
            with self.assertRaises(ValueError):
                load_bloom_scanner(
                    empty_bloom_path,
                    environ={PRIVACY_KEY_ENV: key_hex, PRIVACY_REQUIRE_BLOOM_ENV: "1"},
                )

            # Missing key skips cleanly by default, and fails closed with FW_PRIVACY_REQUIRE_BLOOM=1.
            self.assertIsNone(load_bloom_scanner(bloom_path, environ={}))
            with self.assertRaises(RuntimeError):
                load_bloom_scanner(bloom_path, environ={PRIVACY_REQUIRE_BLOOM_ENV: "1"})

            # Env var resolution inside findings() when bloom_scanner is omitted.
            env_patch = {
                PRIVACY_KEY_ENV: key_hex,
                PRIVACY_BLOOM_FILE_ENV: str(bloom_path),
            }
            with patch.dict(os.environ, env_patch, clear=False):
                self.assertIn(
                    "local keyed privacy filter match (bloom_v1)",
                    findings(b"DESKTOP-9X4K2M1", b"src/app.py", local_rules=EMPTY_LOCAL_RULES),
                )

    def test_keyed_bloom_zero_false_positives_over_100k_benign_words(self):
        tokens = [f"priv_secret_token_{i:03d}" for i in range(256)]
        benign = [f"benign_code_identifier_{i:06d}" for i in range(100_000)]
        for seed in (0x11, 0x37, 0x73, 0xA5, 0xEF):
            key = bytes([seed] * 32)
            bloom = _bloom_mod.generate_filter(key=key, tokens=tokens)
            encoded = bloom.to_json_bytes()
            self.assertLessEqual(len(encoded), _bloom_mod.MAX_FIXTURE_BYTES)
            loaded = _bloom_mod.KeyedBloomFilter.from_json_bytes(encoded)
            loaded.validate_for_key(key, require_non_empty=True)
            fps = sum(1 for word in benign if loaded.contains_canonical(key, word))
            self.assertEqual(fps, 0, f"seed 0x{seed:02x} had {fps} false positives")

    def test_orbis_scoped_token_pattern_detected(self):
        tok = b"orb_v1." + b"a1b2c3d4" * 4
        self.assertIn("provider credential", findings(tok, b"src/a.rs", local_rules=EMPTY_LOCAL_RULES))
        self.assertNotIn("provider credential", findings(b"orb_v1.", b"src/a.rs", local_rules=EMPTY_LOCAL_RULES))
