"""Static checks on the Tauri v2 desktop shell (desktop/), with no cargo, npm or WebView: the window's
CSP is strict and local-only, the bundle carries no updater, telemetry or open-source export URLs, the packages stay
MIT-licensed and unpublished, the shell code has no Tkinter, no unsafe Rust and no outbound network client, and the
TypeScript types match the Rust serialized contract (schema version, struct fields, enum values) without any field
named for a raw secret.

    python -I -B -X utf8 -m unittest discover -s tests -t . -p "test_tauri_commercial_invariants.py"
"""
import json
import os
import re
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DESKTOP = os.path.join(ROOT, 'desktop')
WEB_SRC = os.path.join(DESKTOP, 'src')
TAURI = os.path.join(DESKTOP, 'src-tauri')
RUST_SRC = os.path.join(TAURI, 'src')
TAURI_CONF = os.path.join(TAURI, 'tauri.conf.json')
CARGO_TOML = os.path.join(TAURI, 'Cargo.toml')
PACKAGE_JSON = os.path.join(DESKTOP, 'package.json')
CAPABILITIES = os.path.join(TAURI, 'capabilities')
INDEX_HTML = os.path.join(DESKTOP, 'index.html')
TYPES_TS = os.path.join(WEB_SRC, 'types.ts')
DEMO_TS = os.path.join(WEB_SRC, 'demo.ts')
CONTRACT_RS = os.path.join(RUST_SRC, 'contract.rs')
PROVIDERS_RS = os.path.join(RUST_SRC, 'providers.rs')
# Serialized Rust modules whose shapes types.ts mirrors, each with the TS name of any item named differently there
# (the provider registry's enums carry a `Registry` prefix in TS so they don't clash with the legacy contract ones).
CONTRACT_MODULES = ((CONTRACT_RS, {}), (PROVIDERS_RS, {'AuthMode': 'RegistryAuthMode', 'Protocol': 'RegistryProtocol'}))
HEADLESS_STATUS = os.path.join(ROOT, 'rust', 'crates', 'fw-cli', 'src', 'status.rs')

TAURI_SCHEMA_URL = 'https://schema.tauri.app/config/2'
WEB_EXTS = ('.ts', '.tsx')
TEST_SUFFIXES = ('.test.ts', '.test.tsx')

# Hosts a URL may name: the machine itself and Tauri's own IPC / asset origins.
LOCAL_HOSTS = frozenset({'localhost', '127.0.0.1', '[::1]', 'ipc.localhost', 'tauri.localhost', 'asset.localhost'})
# The private media protocol, which only loads pictures, video and audio: allowed in these CSP directives and in the one
# web module that builds the element URL, never as a general local host.
MEDIA_PROTOCOL_SOURCES = frozenset({'orbis-media:', 'http://orbis-media.localhost'})
MEDIA_PROTOCOL_DIRECTIVES = ('img-src', 'media-src')
MEDIA_URL_TS = os.path.join(WEB_SRC, 'daemonMedia.ts')
# CSP source keywords and local schemes the window may use.
CSP_LOCAL_SOURCES = frozenset({"'self'", "'none'", 'data:', 'ipc:', 'asset:', 'tauri:', 'blob:'})
# The one inline script allowed by hash, in script-src only: PREVIEW_LINK_SCRIPT, which reports web links clicked in a
# sandboxed HTML preview. desktop/src/previewSandbox.test.ts checks that the hash is that script's.
CSP_PREVIEW_LINK_HASH = "'sha256-Lc5YfLOYGnZH2D7G5X7rxFMbwgQWKkwnG2jlOLYuV9M='"
CSP_FORBIDDEN_TOKENS = ("'unsafe-eval'", "'wasm-unsafe-eval'", "'unsafe-hashes'", '*')
# Directives that load code or send data; every source in them must be local.
CSP_STRICT_DIRECTIVES = ('default-src', 'script-src', 'script-src-elem', 'script-src-attr', 'connect-src',
                         'frame-src', 'child-src', 'worker-src', 'object-src', 'form-action')
# Words that mark an updater, crash/usage reporting, or a public package/source destination.
EXPORT_TELEMETRY_MARKERS = ('telemetry', 'analytics', 'sentry', 'posthog', 'mixpanel', 'segment.io', 'datadog',
                            'bugsnag', 'amplitude', 'crashlytics', 'updater', 'github.com', 'gitlab.com',
                            'npmjs', 'crates.io', 'opensource', 'open-source')
# Tauri plugins that reach the network or the shell; the window needs none of them.
FORBIDDEN_TAURI_PLUGINS = ('tauri-plugin-http', 'tauri-plugin-updater', 'tauri-plugin-websocket',
                           'tauri-plugin-upload', 'tauri-plugin-shell', '@tauri-apps/plugin-http',
                           '@tauri-apps/plugin-updater', '@tauri-apps/plugin-websocket',
                           '@tauri-apps/plugin-upload', '@tauri-apps/plugin-shell')
FORBIDDEN_PERMISSION_PREFIXES = ('http:', 'updater:', 'websocket:', 'upload:', 'shell:')
# Rust crates and std modules that open sockets or make HTTP requests.
RUST_NETWORK_CRATES = ('reqwest', 'hyper', 'ureq', 'surf', 'isahc', 'curl', 'attohttpc', 'tungstenite',
                       'tokio-tungstenite', 'websocket', 'awc', 'minreq')
# `std::net` is allowed only for its plain IP address value types (parsing a host string opens nothing).
RUST_NETWORK_PATTERNS = (r'\breqwest\b', r'\bhyper\b', r'\bureq\b', r'\bisahc\b',
                         r'\bstd\s*::\s*net\b(?!\s*::\s*(?:IpAddr|Ipv4Addr|Ipv6Addr)\b)', r'\bToSocketAddrs\b',
                         r'\bTcpStream\b', r'\bTcpListener\b', r'\bUdpSocket\b', r'\btungstenite\b')
# The single exception: the opt-in fw-daemon loopback client may open a `TcpStream` to 127.0.0.1 in production code
# (its `#[cfg(test)]` module may also bind a loopback `TcpListener`). `test_loopback_client_dials_only_ipv4_loopback`
# pins how it dials; every other Rust file stays socket-free.
LOOPBACK_CLIENT_RS = os.path.join(RUST_SRC, 'daemon_client.rs')
LOOPBACK_CLIENT_ALLOWED_PATTERNS = frozenset({r'\bstd\s*::\s*net\b(?!\s*::\s*(?:IpAddr|Ipv4Addr|Ipv6Addr)\b)',
                                              r'\bTcpStream\b'})
# npm packages and browser APIs that make requests outside Tauri's IPC.
WEB_NETWORK_PACKAGES = ('axios', 'node-fetch', 'cross-fetch', 'ky', 'got', 'superagent', 'socket.io-client',
                        'ws', 'isomorphic-fetch')
# Checked against code with string contents blanked (quote marks stay, so a literal fetch target still shows).
WEB_NETWORK_PATTERNS = (r'\bXMLHttpRequest\b', r'\bWebSocket\b', r'\bEventSource\b', r'\bsendBeacon\b',
                        r'\b(?:window|globalThis|self)\s*\.\s*fetch\b', r'\bfetch\s*\(\s*["\'`]',
                        r'\bfetch\s*\(\s*new\s+(?:URL|Request)\b')
# Checked against code with string contents kept.
WEB_REMOTE_IMPORT = re.compile(r'\bimport\s*\(\s*["\'`](?:https?:)?//', re.IGNORECASE)
TKINTER_PATTERN = re.compile(r'tkinter|\bTk\s*\(|\bttk\b', re.IGNORECASE)
UNSAFE_PATTERN = re.compile(r'\bunsafe\b')
# `unsafe_code` lint assertions are the one allowed spelling of the word.
UNSAFE_LINT_ALLOWED = re.compile(r'#!?\[\s*(?:forbid|deny)\s*\(\s*unsafe_code\s*\)\s*\]')
URL_PATTERN = re.compile(r'\b(?:https?|wss?|ftp)://([^\s"\'`<>/?#\\]+)', re.IGNORECASE)
RUST_RAW_STRING = re.compile(r'b?r(#*)"')
RUST_TEST_MODULE = re.compile(r'#\[cfg\(test\)\]\s*(?:pub(?:\((?:super|crate|self)\))?\s+)?mod\s+\w+\s*\{')
SCHEMA_CONST_RS = re.compile(r'pub\s+const\s+DASHBOARD_SCHEMA\s*:\s*u\d+\s*=\s*(\d+)\s*;')
SCHEMA_CONST_TS = re.compile(r'export\s+const\s+DASHBOARD_SCHEMA\b[^=]*=\s*(\d+)')
SCHEMA_CONST_PY = re.compile(r'^DASHBOARD_SCHEMA\s*=\s*(\d+)\s*$', re.MULTILINE)
SCHEMA_LITERAL_TS = re.compile(r'\bschema\s*:\s*(\d+)\b')
# Name parts that mark a field as carrying a credential value (split on '_'; `key` alone names env var names).
SECRET_NAME_PARTS = frozenset({'secret', 'secrets', 'token', 'tokens', 'password', 'passwd', 'passphrase',
                               'credential', 'credentials', 'cookie', 'cookies', 'authorization', 'bearer',
                               'jwt', 'otp', 'pin', 'privkey', 'apikey'})
SECRET_NAME_PAIRS = frozenset({('api', 'key'), ('private', 'key'), ('access', 'key'), ('session', 'key'),
                               ('license', 'key'), ('auth', 'key'), ('signing', 'key'), ('client', 'secret'),
                               ('refresh', 'token'), ('access', 'token')})
# A final name part that makes the field metadata about a credential, never its value: an env var name or a flag.
SECRET_METADATA_SUFFIXES = frozenset({'env', 'present'})


def read(path):
    with open(path, encoding='utf-8') as f:
        return f.read()


def files_under(folder, exts):
    out = []
    for dirpath, dirnames, filenames in os.walk(folder):
        dirnames[:] = [d for d in dirnames if d not in ('node_modules', 'target', 'gen', 'dist')]
        out.extend(os.path.join(dirpath, n) for n in sorted(filenames) if n.endswith(exts))
    return sorted(out)


def rel(path):
    return os.path.relpath(path, ROOT).replace(os.sep, '/')


def strip_source(text, rust):
    """Return (no_comments, no_comments_or_strings): same length and newlines as `text`, comments blanked; the second
    also blanks string and char literal contents so keyword scans and brace matching see only code."""
    keep = list(text)
    code = list(text)
    i, n = 0, len(text)

    def blank(buf, start, end):
        for k in range(start, end):
            if buf[k] not in '\r\n':
                buf[k] = ' '

    while i < n:
        c = text[i]
        two = text[i:i + 2]
        if two == '//':
            end = text.find('\n', i)
            end = n if end < 0 else end
            blank(keep, i, end)
            blank(code, i, end)
            i = end
        elif two == '/*':
            depth, j = 1, i + 2
            while j < n and depth:
                if text.startswith('/*', j) and rust:
                    depth, j = depth + 1, j + 2
                elif text.startswith('*/', j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            blank(keep, i, j)
            blank(code, i, j)
            i = j
        elif rust and RUST_RAW_STRING.match(text, i) and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == '_')):
            m = RUST_RAW_STRING.match(text, i)
            close = '"' + m.group(1)
            end = text.find(close, m.end())
            end = n if end < 0 else end + len(close)
            blank(code, m.end(), end - len(close))
            i = end
        elif c == '"' or (not rust and c in '\'`'):
            j = i + 1
            while j < n and text[j] != c:
                j += 2 if text[j] == '\\' else 1
            blank(code, i + 1, min(j, n))
            i = j + 1
        elif rust and c == "'":
            m = re.match(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'", text[i:])
            if m:
                blank(code, i + 1, i + m.end() - 1)
                i += m.end()
            else:
                i += 1  # a lifetime such as 'a
        else:
            i += 1
    return ''.join(keep), ''.join(code)


def rust_non_test_spans(code):
    """Character spans of `code` (strings already blanked) outside `#[cfg(test)] mod x { ... }` blocks."""
    spans, pos = [], 0
    for m in RUST_TEST_MODULE.finditer(code):
        if m.start() < pos:
            continue
        depth, j = 1, m.end()
        while j < len(code) and depth:
            depth += {'{': 1, '}': -1}.get(code[j], 0)
            j += 1
        if depth:
            raise AssertionError('unbalanced test module braces')
        spans.append((pos, m.start()))
        pos = j
    spans.append((pos, len(code)))
    return spans


def production_rust(path):
    """(comments stripped, comments and strings stripped) Rust text with `#[cfg(test)]` modules removed."""
    keep, code = strip_source(read(path), rust=True)
    spans = rust_non_test_spans(code)
    return ''.join(keep[a:b] for a, b in spans), ''.join(code[a:b] for a, b in spans)


def production_web_files():
    return [p for p in files_under(WEB_SRC, WEB_EXTS) if not p.endswith(TEST_SUFFIXES)]


def external_hosts(text):
    hosts = []
    for m in URL_PATTERN.finditer(text):
        if url_host(m.group(1)) not in LOCAL_HOSTS:
            hosts.append(m.group(0))
    return hosts


def url_host(authority):
    """The lower-cased host of a URL authority: no userinfo, no port, IPv6 kept in brackets."""
    host = authority.lower().rsplit('@', 1)[-1]
    if host.startswith('['):
        return host[:host.find(']') + 1] if ']' in host else host
    return host.split(':', 1)[0].rstrip(').,;]}')


def csp_directives(csp):
    out = {}
    for part in csp.split(';'):
        words = part.split()
        if words:
            out[words[0].lower()] = words[1:]
    return out


def without_media_sources(csp):
    """The CSP with the media protocol dropped from the only directives that may name it."""
    return '; '.join(
        ' '.join([name] + [v for v in values
                           if name not in MEDIA_PROTOCOL_DIRECTIVES or v not in MEDIA_PROTOCOL_SOURCES])
        for name, values in csp_directives(csp).items())


def is_local_csp_source(source):
    if source.lower() in CSP_LOCAL_SOURCES:
        return True
    m = re.fullmatch(r'(?:https?|wss?)://([^/]+)/?', source, re.IGNORECASE)
    if not m:
        return False
    return url_host(m.group(1)) in LOCAL_HOSTS


def secret_name(name):
    parts = [p for p in re.split(r'[_\-]+|(?<=[a-z0-9])(?=[A-Z])', name) if p]
    lower = [p.lower() for p in parts]
    if lower and lower[-1] in SECRET_METADATA_SUFFIXES:
        return False
    if any(p in SECRET_NAME_PARTS for p in lower):
        return True
    return any(pair in SECRET_NAME_PAIRS for pair in zip(lower, lower[1:]))


def rust_serialized_items(path):
    """{name: (kind, [serialized field or variant names])} for every `#[derive(..Serialize..)]` struct or enum."""
    keep, code = strip_source(read(path), rust=True)
    spans = rust_non_test_spans(code)
    items = {}
    pattern = re.compile(r'#\[derive\(([^)]*)\)\]\s*((?:#\[[^\]]*\]\s*)*)pub\s+(struct|enum)\s+(\w+)\s*\{')
    for m in pattern.finditer(code):
        if 'Serialize' not in m.group(1) or not any(a <= m.start() < b for a, b in spans):
            continue
        attrs, kind, name = keep[m.start(2):m.end(2)], m.group(3), m.group(4)
        depth, j = 1, m.end()
        while depth:
            depth += {'{': 1, '}': -1}.get(code[j], 0)
            j += 1
        body = keep[m.end():j - 1]
        if kind == 'struct':
            members = re.findall(r'^\s*(?:#\[[^\]]*\]\s*)*pub\s+(\w+)\s*:', body, re.MULTILINE)
            renames = re.findall(r'#\[serde\([^)]*rename\s*=\s*"([^"]+)"', body)
            members += renames
        else:
            variants = re.findall(r'^\s*(?:#\[[^\]]*\]\s*)*([A-Z]\w*)\s*(?:,|$)', body, re.MULTILINE)
            if 'rename_all = "snake_case"' in attrs:
                variants = [re.sub(r'(?<!^)(?=[A-Z])', '_', v).lower() for v in variants]
            members = variants
        items[name] = (kind, members)
    return items


def contract_items():
    """rust_serialized_items over CONTRACT_MODULES, keyed by TS name; a duplicate name across modules is an error."""
    items = {}
    for path, ts_names in CONTRACT_MODULES:
        for name, item in rust_serialized_items(path).items():
            key = ts_names.get(name, name)
            if key in items:
                raise AssertionError(f'{rel(path)} {name} collides with another serialized item named {key}')
            items[key] = item
    return items


def ts_interfaces(text):
    out = {}
    for m in re.finditer(r'export\s+interface\s+(\w+)\s*\{([^}]*)\}', text):
        out[m.group(1)] = re.findall(r'^\s*(\w+)\??\s*:', m.group(2), re.MULTILINE)
    return out


def ts_string_unions(text):
    out = {}
    for m in re.finditer(r'export\s+type\s+(\w+)\s*=\s*((?:\|\s*)?"[^"]*"(?:\s*\|\s*"[^"]*")*)\s*;', text):
        out[m.group(1)] = re.findall(r'"([^"]*)"', m.group(2))
    return out


class HelperTests(unittest.TestCase):
    """The scanners themselves: a passing suite must mean the invariants hold, not that the scan saw nothing."""

    def test_strip_keeps_urls_in_strings_and_drops_comments(self):
        keep, code = strip_source('let u = "https://evil.example/x"; // https://doc.example\n', rust=True)
        self.assertIn('https://evil.example/x', keep)
        self.assertNotIn('doc.example', keep)
        self.assertNotIn('evil.example', code)
        self.assertEqual(len(keep), len(code))

    def test_strip_handles_rust_raw_strings_chars_and_lifetimes(self):
        src = "fn f<'a>(x: &'a str) -> char { let _ = r#\"unsafe {\"#; '{' }\nunsafe { }"
        _, code = strip_source(src, rust=True)
        self.assertEqual(len(UNSAFE_PATTERN.findall(code)), 1)
        self.assertEqual(code.count('{'), code.count('}'))

    def test_test_modules_are_cut_out(self):
        src = 'fn a() {}\n#[cfg(test)]\npub(super) mod tests {\n fn b() { let s = "}"; }\n}\nfn c() {}\n'
        keep, code = strip_source(src, rust=True)
        prod = ''.join(code[a:b] for a, b in rust_non_test_spans(code))
        self.assertIn('fn a', prod)
        self.assertIn('fn c', prod)
        self.assertNotIn('fn b', prod)

    def test_external_hosts_allows_only_local(self):
        self.assertEqual(external_hosts('http://localhost:1420 http://127.0.0.1/x http://ipc.localhost'), [])
        self.assertEqual(len(external_hosts('see https://api.example.com/v1 and wss://x.io')), 2)
        self.assertEqual(len(external_hosts('https://localhost.evil.com/')), 1)

    def test_rust_network_patterns_allow_only_ip_value_types(self):
        def hits(code):
            return any(re.search(p, code) for p in RUST_NETWORK_PATTERNS)
        for ok in ('host.parse::<std::net::IpAddr>()', 'std::net::Ipv4Addr::LOCALHOST', 'std :: net :: Ipv6Addr'):
            self.assertFalse(hits(ok), ok)
        for bad in ('use std::net;', 'use std::net::{IpAddr, TcpStream};', 'std::net::TcpStream::connect(a)',
                    'std::net::IpAddrX', 'addr.to_socket_addrs() as ToSocketAddrs', 'std::net::UdpSocket'):
            self.assertTrue(hits(bad), bad)

    def test_secret_name_detection(self):
        for bad in ('api_key', 'access_token', 'password', 'client_secret', 'refreshToken', 'session_key', 'cookie',
                    'api_key_value', 'env_token'):
            self.assertTrue(secret_name(bad), bad)
        for ok in ('key_env_names', 'meter_source', 'reason', 'file_name', 'zip_bytes', 'weekly_left_m',
                   'api_key_env', 'api_key_present'):
            self.assertFalse(secret_name(ok), ok)

    def test_csp_source_classifier(self):
        self.assertTrue(is_local_csp_source("'self'"))
        self.assertTrue(is_local_csp_source('http://ipc.localhost'))
        self.assertFalse(is_local_csp_source('https://cdn.example.com'))
        self.assertFalse(is_local_csp_source('https:'))
        self.assertFalse(is_local_csp_source('*.example.com'))
        self.assertFalse(is_local_csp_source('http://orbis-media.localhost'))

    def test_media_protocol_is_dropped_only_from_media_directives(self):
        source = 'http://orbis-media.localhost'
        csp = without_media_sources(f"img-src 'self' {source}; media-src {source}; connect-src {source}")
        self.assertEqual(csp, f"img-src 'self'; media-src; connect-src {source}")


class TauriConfigTests(unittest.TestCase):
    """1. tauri.conf.json: strict, local-only CSP; no updater, telemetry or OSS export destinations."""

    @classmethod
    def setUpClass(cls):
        cls.raw = read(TAURI_CONF)
        cls.conf = json.loads(cls.raw)
        cls.csp = cls.conf.get('app', {}).get('security', {}).get('csp')

    def test_csp_is_set_as_a_string(self):
        self.assertIsInstance(self.csp, str, 'app.security.csp must be set (null disables the CSP)')
        self.assertTrue(self.csp.strip())

    def test_csp_has_no_unsafe_eval_or_wildcards(self):
        tokens = [t for words in csp_directives(self.csp).values() for t in words]
        for bad in CSP_FORBIDDEN_TOKENS:
            self.assertNotIn(bad, tokens, f'CSP must not allow {bad}')
        self.assertFalse(any(t.startswith('*') or t.lower() in ('http:', 'https:', 'ws:', 'wss:') for t in tokens),
                         f'CSP must not allow whole schemes or wildcard hosts: {tokens}')

    def test_csp_default_src_is_self(self):
        directives = csp_directives(self.csp)
        self.assertIn('default-src', directives)
        self.assertEqual(directives['default-src'], ["'self'"])

    def test_script_and_connect_sources_are_local(self):
        directives = csp_directives(self.csp)
        for name in CSP_STRICT_DIRECTIVES:
            for source in directives.get(name, []):
                if name == 'script-src' and source == CSP_PREVIEW_LINK_HASH:
                    continue
                self.assertTrue(is_local_csp_source(source), f'{name} allows non-local source {source}')
        self.assertNotIn("'unsafe-inline'", directives.get('script-src', directives['default-src']))

    def test_media_protocol_is_scoped_to_images_and_media(self):
        for name, values in csp_directives(self.csp).items():
            if name not in MEDIA_PROTOCOL_DIRECTIVES:
                self.assertFalse(MEDIA_PROTOCOL_SOURCES.intersection(values), f'{name} names the media protocol')

    def test_no_dangerous_csp_or_ipc_overrides(self):
        security = self.conf.get('app', {}).get('security', {})
        self.assertFalse(security.get('dangerousDisableAssetCspModification'))
        self.assertNotIn('dangerousRemoteDomainIpcAccess', security)
        self.assertFalse(self.conf.get('app', {}).get('withGlobalTauri', False))

    def test_frontend_is_bundled_not_remote(self):
        dist = self.conf.get('build', {}).get('frontendDist', '')
        self.assertFalse(re.match(r'(?i)^[a-z]+://', dist), f'frontendDist must be a local folder, got {dist}')
        for window in self.conf.get('app', {}).get('windows', []):
            url = window.get('url', '')
            self.assertFalse(external_hosts(url), f'window loads a remote url {url}')

    def test_no_external_urls_anywhere_in_config(self):
        # `$schema` is editor metadata the app never loads; every other value must stay local.
        self.assertEqual(self.conf.get('$schema'), TAURI_SCHEMA_URL)
        runtime = json.loads(json.dumps({k: v for k, v in self.conf.items() if k != '$schema'}))
        runtime['app']['security']['csp'] = without_media_sources(self.csp)
        self.assertEqual(external_hosts(json.dumps(runtime)), [], 'tauri.conf.json names a non-local URL')

    def test_no_updater_telemetry_or_export_markers(self):
        lowered = self.raw.lower()
        for marker in EXPORT_TELEMETRY_MARKERS:
            self.assertNotIn(marker, lowered, f'tauri.conf.json mentions {marker}')
        self.assertNotIn('updater', self.conf.get('plugins', {}))
        self.assertFalse(self.conf.get('bundle', {}).get('createUpdaterArtifacts', False))

    def test_capabilities_grant_no_network_or_shell_permissions(self):
        files = files_under(CAPABILITIES, ('.json',))
        self.assertTrue(files, 'no capability files found')
        for path in files:
            cap = json.loads(read(path))
            self.assertNotIn('remote', cap, f'{rel(path)} grants IPC to remote origins')
            for perm in cap.get('permissions', []):
                ident = perm if isinstance(perm, str) else perm.get('identifier', '')
                self.assertFalse(ident.startswith(FORBIDDEN_PERMISSION_PREFIXES), f'{rel(path)} grants {ident}')

    def test_packages_are_mit_and_unpublished(self):
        pkg = json.loads(read(PACKAGE_JSON))
        self.assertIs(pkg.get('private'), True)
        self.assertEqual(pkg.get('license'), 'MIT')
        self.assertNotIn('repository', pkg)
        self.assertNotIn('publishConfig', pkg)
        cargo = read(CARGO_TOML)
        self.assertRegex(cargo, r'(?m)^publish\s*=\s*false\s*$')
        self.assertRegex(cargo, r'(?m)^license\s*=\s*"MIT"\s*$')
        self.assertNotRegex(cargo, r'(?m)^repository\s*=')

    def test_no_network_or_updater_plugins_in_dependencies(self):
        pkg = json.loads(read(PACKAGE_JSON))
        deps = set(pkg.get('dependencies', {})) | set(pkg.get('devDependencies', {}))
        cargo = read(CARGO_TOML)
        cargo_deps = set(re.findall(r'(?m)^([A-Za-z0-9_\-]+)\s*=', cargo.split('[dependencies]', 1)[-1]))
        for name in FORBIDDEN_TAURI_PLUGINS:
            self.assertNotIn(name, deps)
            self.assertNotIn(name, cargo_deps)
        for name in WEB_NETWORK_PACKAGES:
            self.assertNotIn(name, deps, f'package.json depends on network client {name}')
        for name in RUST_NETWORK_CRATES:
            self.assertNotIn(name, cargo_deps, f'Cargo.toml depends on network crate {name}')


class ShellSourceHygieneTests(unittest.TestCase):
    """2. desktop/src and desktop/src-tauri/src: no Tkinter, no unsafe Rust, no outbound network."""

    @classmethod
    def setUpClass(cls):
        cls.web_files = production_web_files()
        cls.all_web_files = files_under(WEB_SRC, WEB_EXTS)
        cls.rust_files = files_under(RUST_SRC, ('.rs',))

    def test_sources_exist(self):
        self.assertTrue(self.web_files, 'no TypeScript sources found')
        self.assertTrue(self.rust_files, 'no Rust sources found')
        self.assertIn(CONTRACT_RS, self.rust_files)
        self.assertIn(TYPES_TS, self.web_files)

    def test_no_tkinter_anywhere(self):
        for path in self.all_web_files + self.rust_files + [INDEX_HTML, CARGO_TOML, PACKAGE_JSON]:
            self.assertIsNone(TKINTER_PATTERN.search(read(path)), f'{rel(path)} references Tkinter')

    def test_no_unsafe_rust(self):
        for path in self.rust_files:
            _, code = strip_source(read(path), rust=True)
            code = UNSAFE_LINT_ALLOWED.sub(' ', code)
            hits = [code.count('\n', 0, m.start()) + 1 for m in UNSAFE_PATTERN.finditer(code)]
            self.assertEqual(hits, [], f'{rel(path)} uses unsafe at lines {hits}')

    def test_unsafe_code_lint_is_never_relaxed(self):
        for path in self.rust_files:
            _, code = strip_source(read(path), rust=True)
            self.assertNotRegex(code, r'#!?\[\s*(?:allow|warn)\s*\(\s*unsafe_code\s*\)')

    def test_rust_has_no_network_client(self):
        for path in self.rust_files:
            _, code = strip_source(read(path), rust=True)
            if path == LOOPBACK_CLIENT_RS:
                _, code = production_rust(path)
            for pattern in RUST_NETWORK_PATTERNS:
                if path == LOOPBACK_CLIENT_RS and pattern in LOOPBACK_CLIENT_ALLOWED_PATTERNS:
                    continue
                self.assertIsNone(re.search(pattern, code), f'{rel(path)} matches network pattern {pattern}')

    def test_loopback_client_dials_only_ipv4_loopback(self):
        # The one socket exception: daemon_client.rs reads fw-daemon's bearer-auth API on 127.0.0.1 and nothing else.
        self.assertIn(LOOPBACK_CLIENT_RS, self.rust_files)
        _, code = production_rust(LOOPBACK_CLIENT_RS)
        self.assertRegex(code, r'SocketAddrV4\s*::\s*new\s*\(\s*Ipv4Addr\s*::\s*LOCALHOST\s*,')
        self.assertRegex(code, r'TcpStream\s*::\s*connect_timeout\s*\(')
        self.assertRegex(code, r'\.is_loopback\s*\(\s*\)')
        for forbidden in (r'TcpStream\s*::\s*connect\s*\(', r'\bToSocketAddrs\b', r'\bto_socket_addrs\b',
                          r'\bTcpListener\b', r'\bUdpSocket\b', r'\bIpv6Addr\b', r'\bUNSPECIFIED\b',
                          r'Ipv4Addr\s*::\s*new\b', r'\.parse\s*::\s*<\s*(?:Ip|Socket)'):
            self.assertIsNone(re.search(forbidden, code), f'daemon_client.rs production code matches {forbidden}')
        self.assertEqual(len(re.findall(r'TcpStream\s*::\s*connect_timeout\s*\(', code)), 1)
        for name, (kind, members) in rust_serialized_items(LOOPBACK_CLIENT_RS).items():
            self.assertFalse(secret_name(name), f'daemon_client.rs {name} names a secret')
            if kind == 'struct':
                for member in members:
                    self.assertFalse(secret_name(member), f'daemon_client.rs {name}.{member} names a secret')

    def test_rust_production_code_names_no_external_url(self):
        for path in self.rust_files:
            keep, _ = production_rust(path)
            self.assertEqual(external_hosts(keep), [], f'{rel(path)} names a non-local URL outside tests')

    def test_web_has_no_network_api(self):
        for path in self.web_files:
            keep, code = strip_source(read(path), rust=False)
            for pattern in WEB_NETWORK_PATTERNS:
                self.assertIsNone(re.search(pattern, code), f'{rel(path)} matches network pattern {pattern}')
            self.assertIsNone(WEB_REMOTE_IMPORT.search(keep), f'{rel(path)} imports code from a URL')

    def test_web_production_code_names_no_external_url(self):
        for path in self.web_files:
            keep, _ = strip_source(read(path), rust=False)
            if path == MEDIA_URL_TS:
                keep = keep.replace('"http://orbis-media.localhost"', '""')
            self.assertEqual(external_hosts(keep), [], f'{rel(path)} names a non-local URL')
        self.assertEqual(external_hosts(read(INDEX_HTML)), [], 'index.html names a non-local URL')

    def test_web_imports_only_known_packages(self):
        pkg = json.loads(read(PACKAGE_JSON))
        allowed = set(pkg.get('dependencies', {})) | set(pkg.get('devDependencies', {}))
        for path in self.all_web_files:
            for spec in re.findall(r'(?m)^\s*import\s[^;]*?from\s+["\']([^"\']+)["\']', read(path)):
                if spec.startswith('.'):
                    continue
                base = '/'.join(spec.split('/')[:2]) if spec.startswith('@') else spec.split('/')[0]
                self.assertIn(base, allowed, f'{rel(path)} imports undeclared package {spec}')
                self.assertNotIn(base, WEB_NETWORK_PACKAGES)

    def test_index_html_loads_only_local_scripts(self):
        for src in re.findall(r'<script[^>]*\bsrc\s*=\s*["\']([^"\']+)["\']', read(INDEX_HTML), re.IGNORECASE):
            self.assertTrue(src.startswith('/') and not src.startswith('//'), f'index.html loads remote script {src}')


class ContractParityTests(unittest.TestCase):
    """3. types.ts and the serialized Rust modules (contract.rs, providers.rs): one schema version, matching shapes,
    no raw secret field names."""

    @classmethod
    def setUpClass(cls):
        cls.types_ts = read(TYPES_TS)
        cls.contract = read(CONTRACT_RS)
        cls.rust_items = contract_items()
        cls.ts_interfaces = ts_interfaces(cls.types_ts)
        cls.ts_unions = ts_string_unions(cls.types_ts)

    def rust_schema(self):
        m = SCHEMA_CONST_RS.search(self.contract)
        self.assertIsNotNone(m, 'contract.rs must declare pub const DASHBOARD_SCHEMA')
        return int(m.group(1))

    def test_schema_matches_headless_source_of_truth(self):
        m = SCHEMA_CONST_RS.search(read(HEADLESS_STATUS))
        self.assertIsNotNone(m, 'fw-cli status.rs must declare DASHBOARD_SCHEMA')
        self.assertEqual(int(m.group(1)), self.rust_schema())

    def test_typescript_schema_matches_rust(self):
        rust = self.rust_schema()
        declared = SCHEMA_CONST_TS.search(self.types_ts)
        if declared:
            self.assertEqual(int(declared.group(1)), rust, 'types.ts DASHBOARD_SCHEMA differs from contract.rs')
        self.assertIn('schema', self.ts_interfaces['DashboardSnapshot'])
        self.assertRegex(self.types_ts, r'\bschema\s*:\s*number\b')
        literals = []
        for path in files_under(WEB_SRC, WEB_EXTS):
            literals += [(rel(path), int(v)) for v in SCHEMA_LITERAL_TS.findall(read(path))]
        self.assertIn(rel(DEMO_TS), {p for p, _ in literals}, 'demo snapshot must carry a schema version')
        for path, value in literals:
            self.assertEqual(value, rust, f'{path} uses schema {value}, contract.rs has {rust}')

    def test_rust_parser_rejects_other_schema_versions(self):
        self.assertRegex(self.contract, r'schema\s*!=\s*Some\(\s*DASHBOARD_SCHEMA\s*\)')
        self.assertRegex(self.contract, r'schema\s*:\s*DASHBOARD_SCHEMA\s*,')

    def test_every_typescript_interface_matches_a_rust_struct(self):
        self.assertTrue(self.ts_interfaces, 'no exported interfaces found in types.ts')
        for name, fields in self.ts_interfaces.items():
            self.assertIn(name, self.rust_items, f'types.ts {name} has no serialized Rust struct')
            kind, rust_fields = self.rust_items[name]
            self.assertEqual(kind, 'struct')
            self.assertEqual(sorted(fields), sorted(rust_fields), f'{name} fields differ between TS and Rust')

    def test_every_serialized_rust_struct_has_a_typescript_interface(self):
        for name, (kind, _) in self.rust_items.items():
            if kind == 'struct':
                self.assertIn(name, self.ts_interfaces, f'serialized Rust struct {name} is missing from types.ts')

    def test_string_unions_match_rust_enums(self):
        for name, values in self.ts_unions.items():
            if name not in self.rust_items:
                continue
            kind, variants = self.rust_items[name]
            self.assertEqual(kind, 'enum')
            self.assertEqual(sorted(values), sorted(variants), f'{name} values differ between TS and Rust')
        for name in ('WatcherState', 'Health', 'AuthMode', 'BurnPolicy', 'LicenseMode'):
            self.assertIn(name, self.ts_unions, f'types.ts is missing union {name}')

    def test_no_serialized_field_is_named_for_a_secret(self):
        # Fields only: enum values such as AuthMode "api_key_env" label a mode and carry no credential.
        structs = {n: m for n, (kind, m) in self.rust_items.items() if kind == 'struct'}
        self.assertTrue(structs, 'no serialized Rust structs found')
        for name, members in structs.items():
            for member in members:
                self.assertFalse(secret_name(member), f'Rust {name}.{member} names a secret')
        for name, fields in self.ts_interfaces.items():
            self.assertFalse(secret_name(name), f'types.ts interface {name} names a secret')
            for field in fields:
                self.assertFalse(secret_name(field), f'types.ts {name}.{field} names a secret')

    def test_key_env_names_carries_names_not_values(self):
        self.assertEqual(self.ts_interfaces['ProviderEntry'].count('key_env_names'), 1)
        self.assertRegex(self.types_ts, r'key_env_names\s*:\s*string\[\]')
        self.assertRegex(self.contract, r'pub\s+key_env_names\s*:\s*Vec<String>')

    def test_shell_error_message_is_fixed_text(self):
        self.assertRegex(self.contract, r'pub\s+message\s*:\s*&\'static\s+str')


if __name__ == '__main__':
    unittest.main()
