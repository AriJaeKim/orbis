"""Static release-readiness check of the Fleet Watch desktop bundle config (Tauri v2).

    python -I -B -X utf8 tools/check_tauri_bundle_config.py [--root DIR] [--json]

Reads desktop/src-tauri/tauri.conf.json, desktop/package.json, desktop/src-tauri/Cargo.toml,
desktop/src-tauri/capabilities/*.json and *.toml, and the inline app.security.capabilities. It never
runs cargo, npm or tauri, never opens the network and writes nothing. Checks a release
build needs before packaging:

  identity  reverse-DNS identifier, non-empty productName, one semver in all three manifests
  icons     bundle.icon lists files that exist on disk inside desktop/src-tauri
  csp       app.security.csp is set, has default-src, no unsafe-eval, only allowlisted local sources
  remote    no capability grants IPC to remote URLs, and every window loads local content only
  updater   no built-in updater plugin, endpoints, permission, dependency (renamed or aliased) or artifacts
  privacy   no telemetry markers; licenses stay MIT and the crate/package stay unpublished

A section of the wrong type (for example "bundle": []) fails its check with a clear message instead of
crashing. Exit 0 when every check passes, 1 when any check fails or a file cannot be read (fail closed).
"""
import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

DESKTOP_DIR = Path("desktop")
TAURI_DIR = DESKTOP_DIR / "src-tauri"
TAURI_CONF = TAURI_DIR / "tauri.conf.json"
PACKAGE_JSON = DESKTOP_DIR / "package.json"
CARGO_TOML = TAURI_DIR / "Cargo.toml"
CAPABILITIES_DIR = "capabilities"
CAPABILITY_LOADERS = {".json": "json", ".toml": "toml"}
# Tauri also accepts JSON5 capabilities; the stdlib cannot parse them, so their presence fails closed.
UNPARSEABLE_CAPABILITY_SUFFIXES = frozenset({".json5"})

# Tauri v2 identifiers: two or more dot-separated labels of ASCII letters, digits and hyphens.
IDENTIFIER_RE = re.compile(r"^[A-Za-z][A-Za-z0-9-]*(\.[A-Za-z0-9][A-Za-z0-9-]*)+$")
PLACEHOLDER_IDENTIFIERS = frozenset({"com.tauri.dev", "com.tauri.app", "com.example.app"})
# macOS treats a bundle identifier ending in .app as the bundle extension.
FORBIDDEN_IDENTIFIER_SUFFIX = ".app"
SEMVER_RE = re.compile(
    r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)"
    r"(?:-((?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*)(?:\.(?:0|[1-9]\d*|\d*[A-Za-z-][0-9A-Za-z-]*))*))?"
    r"(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$")
VERSION_FILE_SUFFIX = ".json"

# CSP allowlist. Every source must match one of these; anything else (a scheme-less host such as
# evil.example.com, a wildcard host, a host:port, any other scheme) counts as external.
ALLOWED_CSP_KEYWORDS = frozenset({"'self'", "'none'", "'unsafe-inline'"})
CSP_NONCE_OR_HASH_RE = re.compile(r"^'(?:nonce|sha256|sha384|sha512)-[A-Za-z0-9+/_=-]+'$", re.IGNORECASE)
LOCAL_SCHEMES = frozenset({"ipc", "asset", "tauri", "data", "blob"})
# The webview's own origins in Tauri v2 (IPC bridge, custom protocol, asset protocol) on Windows/Android.
LOCAL_TAURI_HOSTS = frozenset({"ipc.localhost", "tauri.localhost", "asset.localhost"})
# The same origins on macOS/Linux/iOS: <local scheme>://localhost.
LOCAL_SCHEME_HOST = "localhost"
LOCAL_HOST_SCHEMES = frozenset({"http", "https"})
UNSAFE_CSP_SOURCES = frozenset({"'unsafe-eval'"})
# The app's own media protocol (media_protocol.rs). It may feed images and players, nothing else.
MEDIA_PROTOCOL_SOURCES = frozenset({"orbis-media:", "http://orbis-media.localhost"})
MEDIA_PROTOCOL_DIRECTIVES = frozenset({"img-src", "media-src"})
# Directives whose values are tokens, not source lists.
NON_SOURCE_DIRECTIVES = frozenset({"sandbox", "trusted-types", "require-trusted-types-for",
                                   "upgrade-insecure-requests", "block-all-mixed-content"})
REQUIRED_CSP_DIRECTIVE = "default-src"
SCHEME_RE = re.compile(r"^([A-Za-z][A-Za-z0-9+.-]*):(.*)$", re.DOTALL)

UPDATER_PLUGIN_KEY = "updater"
UPDATER_CRATE = "tauri-plugin-updater"
UPDATER_NPM = "@tauri-apps/plugin-updater"
NPM_ALIAS_PREFIX = "npm:"
UPDATER_PERMISSION_PREFIX = "updater:"
CARGO_DEP_TABLES = ("dependencies", "build-dependencies")
NPM_DEP_TABLES = ("dependencies", "devDependencies", "optionalDependencies")

TELEMETRY_MARKERS = ("telemetry", "analytics", "sentry", "crashreport", "crash-report", "crash_report",
                     "mixpanel", "posthog", "segment.io", "amplitude", "opentelemetry", "bugsnag", "appcenter")
ALLOWED_NPM_LICENSES = frozenset({"MIT"})
ALLOWED_CARGO_LICENSES = frozenset({"MIT"})


class ConfigError(Exception):
    pass


def _load_json(path):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as error:
        raise ConfigError(f"cannot read {path.as_posix()}: {error}") from None


def _load_toml(path):
    try:
        return tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise ConfigError(f"cannot read {path.as_posix()}: {error}") from None


def _result(name, problems):
    return {"check": name, "ok": not problems, "problems": problems}


def _type_name(value):
    return "null" if value is None else type(value).__name__


def _section(data, source, *keys):
    """Return the object at data[keys[0]][keys[1]]..., {} when absent; ConfigError when any level is not an object."""
    node = data
    for depth, key in enumerate(keys):
        if not isinstance(node, dict):
            where = ".".join(keys[:depth]) or "top level"
            raise ConfigError(f"{source} {where} must be an object, got {_type_name(node)}")
        node = node.get(key, {})
    if not isinstance(node, dict):
        raise ConfigError(f"{source} {'.'.join(keys)} must be an object, got {_type_name(node)}")
    return node


def _list_at(data, source, key):
    """Return data[key] as a list, [] when absent; ConfigError when it is not an array."""
    value = data.get(key, [])
    if not isinstance(value, list):
        raise ConfigError(f"{source} {key} must be an array, got {_type_name(value)}")
    return value


def _confined(base, rel, bound=None):
    """Resolve rel against base; ConfigError when the result is outside bound (default base): ../ escape or
    an external absolute path."""
    bound = base if bound is None else bound
    target = (base / rel).resolve()
    try:
        target.relative_to(bound.resolve())
    except ValueError:
        raise ConfigError(f"path {rel!r} is outside {bound.as_posix()}") from None
    return target


def _resolve_version(conf, tauri_dir):
    """Tauri v2 accepts a semver or a path to a package.json whose version it reads (kept inside desktop/)."""
    version = conf.get("version")
    if isinstance(version, str) and version.endswith(VERSION_FILE_SUFFIX):
        target = _confined(tauri_dir, version, bound=tauri_dir.parent)
        return _section(_load_json(target), f"version file {version}").get("version")
    return version


def check_identity(conf, package, cargo, tauri_dir):
    problems = []
    name = conf.get("productName")
    if not isinstance(name, str) or not name.strip():
        problems.append("productName must be a non-empty string")
    ident = conf.get("identifier")
    if not isinstance(ident, str) or not IDENTIFIER_RE.match(ident):
        problems.append(f"identifier {ident!r} is not reverse-DNS (letters, digits, hyphens, 2+ labels)")
    elif ident in PLACEHOLDER_IDENTIFIERS:
        problems.append(f"identifier {ident!r} is a template placeholder")
    elif ident.lower().endswith(FORBIDDEN_IDENTIFIER_SUFFIX):
        problems.append(f"identifier {ident!r} ends in {FORBIDDEN_IDENTIFIER_SUFFIX} (conflicts with macOS bundles)")
    try:
        conf_version = _resolve_version(conf, tauri_dir)
    except ConfigError as error:
        conf_version = None
        problems.append(str(error))
    versions = {"tauri.conf.json": conf_version, "package.json": package.get("version"),
                "Cargo.toml": _section(cargo, "Cargo.toml", "package").get("version")}
    for source, value in versions.items():
        if not isinstance(value, str) or not SEMVER_RE.match(value):
            problems.append(f"{source} version {value!r} is not semver")
    if len({v for v in versions.values() if isinstance(v, str)}) > 1:
        problems.append("version mismatch: " + ", ".join(f"{k}={v}" for k, v in versions.items()))
    return _result("identity", problems)


def check_icons(conf, tauri_dir):
    icons = _section(conf, "tauri.conf.json", "bundle").get("icon")
    if not isinstance(icons, list) or not icons:
        return _result("icons", ["bundle.icon must list at least one icon file"])
    problems = []
    for icon in icons:
        if not isinstance(icon, str) or not icon.strip():
            problems.append(f"bundle.icon entry {icon!r} is not a path")
            continue
        try:
            path = _confined(tauri_dir, icon)
        except ConfigError as error:
            problems.append(f"bundle.icon {error}")
            continue
        if not path.is_file():
            problems.append(f"icon missing on disk: {icon}")
    return _result("icons", problems)


def parse_csp(csp):
    """Return {directive: [sources]} from a CSP string or Tauri's object form."""
    if isinstance(csp, dict):
        out = {}
        for key, value in csp.items():
            sources = value if isinstance(value, list) else str(value).split()
            out[str(key).lower()] = [str(s) for s in sources]
        return out
    out = {}
    for part in str(csp).split(";"):
        tokens = part.split()
        if tokens:
            out[tokens[0].lower()] = tokens[1:]
    return out


def _local_url(url):
    """True for <local scheme>: / <local scheme>://localhost[/path] and http(s)://<local Tauri host>[/path]."""
    match = SCHEME_RE.match(url)
    if not match:
        return False
    scheme, rest = match.group(1).lower(), match.group(2)
    if not rest:
        return scheme in LOCAL_SCHEMES
    if not rest.startswith("//"):
        return False
    authority = rest[2:].split("/", 1)[0].lower()
    if scheme in LOCAL_SCHEMES:
        return authority == LOCAL_SCHEME_HOST
    return scheme in LOCAL_HOST_SCHEMES and authority in LOCAL_TAURI_HOSTS


def _allowed_csp_source(source):
    low = source.lower()
    if low in ALLOWED_CSP_KEYWORDS or CSP_NONCE_OR_HASH_RE.match(source):
        return True
    if low in LOCAL_TAURI_HOSTS:  # scheme-less form of a local host, no port, no wildcard
        return True
    return _local_url(source)


def check_csp(conf):
    security = _section(conf, "tauri.conf.json", "app", "security")
    csp = security.get("csp")
    if not csp:
        return _result("csp", ["app.security.csp is missing or null (Tauri then injects no CSP)"])
    if not isinstance(csp, (str, dict)):
        return _result("csp", [f"app.security.csp must be a string or object, got {_type_name(csp)}"])
    directives = parse_csp(csp)
    problems = []
    if REQUIRED_CSP_DIRECTIVE not in directives:
        problems.append(f"CSP has no {REQUIRED_CSP_DIRECTIVE}")
    for directive, sources in directives.items():
        if directive in NON_SOURCE_DIRECTIVES:
            continue
        for source in sources:
            if source.lower() in UNSAFE_CSP_SOURCES:
                problems.append(f"{directive} allows {source}")
            elif directive in MEDIA_PROTOCOL_DIRECTIVES and source.lower() in MEDIA_PROTOCOL_SOURCES:
                continue
            elif not _allowed_csp_source(source):
                problems.append(f"{directive} allows external or non-allowlisted source {source}")
    if security.get("dangerousDisableAssetCspModification"):
        problems.append("app.security.dangerousDisableAssetCspModification is set")
    return _result("csp", problems)


def _inline_capabilities(conf):
    """Inline capability objects from app.security.capabilities (string entries only reference files)."""
    entries = _list_at(_section(conf, "tauri.conf.json", "app", "security"),
                       "tauri.conf.json app.security", "capabilities")
    return {f"tauri.conf.json app.security.capabilities[{i}]": cap
            for i, cap in enumerate(entries) if not isinstance(cap, str)}


def _all_capabilities(conf, capabilities):
    caps = {}
    def _expand(source, raw):
        if isinstance(raw, list):
            for i, item in enumerate(raw):
                if not isinstance(item, dict):
                    raise ConfigError(f"{source}[{i}] must be an object, got {_type_name(item)}")
                caps[f"{source}[{i}]"] = item
            return
        if not isinstance(raw, dict):
            raise ConfigError(f"{source} must be an object or list, got {_type_name(raw)}")
        nested = raw.get("capabilities")
        if isinstance(nested, list) and "identifier" not in raw and "permissions" not in raw:
            for i, item in enumerate(nested):
                if not isinstance(item, dict):
                    raise ConfigError(f"{source}.capabilities[{i}] must be an object, got {_type_name(item)}")
                caps[f"{source}.capabilities[{i}]"] = item
            return
        caps[source] = raw
    for name, cap in capabilities.items():
        _expand(f"capabilities/{name}", cap)
    for source, cap in _inline_capabilities(conf).items():
        if not isinstance(cap, dict):
            raise ConfigError(f"{source} must be an object, got {_type_name(cap)}")
        caps[source] = cap
    return caps


def check_remote(conf, capabilities):
    problems = []
    for source, cap in _all_capabilities(conf, capabilities).items():
        urls = _list_at(_section(cap, source, "remote"), f"{source} remote", "urls")
        if urls:
            problems.append(f"{source} grants IPC to remote URLs: {', '.join(map(str, urls))}")
    frontend_dist = _section(conf, "tauri.conf.json", "build").get("frontendDist")
    if isinstance(frontend_dist, str) and (frontend_dist.startswith("//") or SCHEME_RE.match(frontend_dist)) and not _local_url(frontend_dist):
        problems.append(f"build.frontendDist loads remote content: {frontend_dist}")
    windows = _list_at(_section(conf, "tauri.conf.json", "app"), "tauri.conf.json app", "windows")
    for index, window in enumerate(windows):
        if not isinstance(window, dict):
            problems.append(f"app.windows[{index}] must be an object, got {_type_name(window)}")
            continue
        url = window.get("url")
        if url is None:
            continue
        if not isinstance(url, str):
            problems.append(f"app.windows[{index}].url must be a string, got {_type_name(url)}")
        elif (url.startswith("//") or SCHEME_RE.match(url)) and not _local_url(url):
            problems.append(f"app.windows[{index}].url loads remote content: {url}")
    return _result("remote", problems)


def _is_updater_crate(name, spec):
    return name == UPDATER_CRATE or (isinstance(spec, dict) and spec.get("package") == UPDATER_CRATE)


def _is_updater_npm(name, spec):
    if name == UPDATER_NPM:
        return True
    alias = NPM_ALIAS_PREFIX + UPDATER_NPM
    return isinstance(spec, str) and (spec == alias or spec.startswith(alias + "@"))


def _matching_deps(manifest, source, tables, matcher):
    hits = []
    for table in tables:
        for name, spec in _section(manifest, source, table).items():
            if matcher(name, spec):
                hits.append(name)
    return hits


def check_updater(conf, package, cargo, capabilities):
    problems = []
    updater = _section(conf, "tauri.conf.json", "plugins").get(UPDATER_PLUGIN_KEY)
    if updater is not None:
        endpoints = updater.get("endpoints") if isinstance(updater, dict) else None
        if isinstance(endpoints, list) and endpoints:
            problems.append(f"plugins.updater.endpoints set: {', '.join(map(str, endpoints))}")
        elif endpoints is not None:
            problems.append(f"plugins.updater.endpoints set (non-list): {endpoints!r}")
        else:
            problems.append("plugins.updater is configured")
    if _section(conf, "tauri.conf.json", "bundle").get("createUpdaterArtifacts"):
        problems.append("bundle.createUpdaterArtifacts is enabled")
    crates = _matching_deps(cargo, "Cargo.toml", CARGO_DEP_TABLES, _is_updater_crate)
    for target_name, target in _section(cargo, "Cargo.toml", "target").items():
        crates += _matching_deps(target, f"Cargo.toml target.{target_name}", CARGO_DEP_TABLES, _is_updater_crate)
    for name in crates:
        shown = name if name == UPDATER_CRATE else f"{name} (renamed {UPDATER_CRATE})"
        problems.append(f"Cargo.toml depends on {shown}")
    for name in _matching_deps(package, "package.json", NPM_DEP_TABLES, _is_updater_npm):
        shown = name if name == UPDATER_NPM else f"{name} (alias of {UPDATER_NPM})"
        problems.append(f"package.json depends on {shown}")
    for source, cap in _all_capabilities(conf, capabilities).items():
        for perm in _list_at(cap, source, "permissions"):
            ident = perm.get("identifier") if isinstance(perm, dict) else perm
            if isinstance(ident, str) and ident.startswith(UPDATER_PERMISSION_PREFIX):
                problems.append(f"{source} grants {ident}")
    return _result("updater", problems)


def check_privacy(conf, package, cargo, capabilities):
    problems = []
    texts = {"tauri.conf.json": conf, "package.json": package, "Cargo.toml": cargo}
    texts.update({f"capabilities/{k}": v for k, v in capabilities.items()})
    for source, data in texts.items():
        blob = json.dumps(data, sort_keys=True, default=str).lower()
        hits = sorted({m for m in TELEMETRY_MARKERS if m in blob})
        if hits:
            problems.append(f"{source} has telemetry markers: {', '.join(hits)}")
    npm_license = package.get("license")
    if npm_license not in ALLOWED_NPM_LICENSES:
        problems.append(f"package.json license {npm_license!r} is not MIT")
    if package.get("private") is not True:
        problems.append("package.json must set private: true")
    pkg = _section(cargo, "Cargo.toml", "package")
    cargo_license = pkg.get("license")
    if cargo_license not in ALLOWED_CARGO_LICENSES:
        problems.append(f"Cargo.toml license {cargo_license!r} is not MIT")
    if pkg.get("publish") is not False:
        problems.append("Cargo.toml must set publish = false")
    bundle_license = _section(conf, "tauri.conf.json", "bundle").get("license")
    if bundle_license is not None and str(bundle_license) not in ALLOWED_CARGO_LICENSES:
        problems.append(f"bundle.license {bundle_license!r} is not MIT")
    return _result("privacy", problems)


def _load_capabilities(tauri_dir):
    folder = tauri_dir / CAPABILITIES_DIR
    out = {}
    if not folder.is_dir():
        return out
    for path in sorted(folder.rglob("*")):
        rel = path.relative_to(folder)
        if rel.parts[-2:-1] == ("schemas",):
            continue
        if not path.is_file():
            continue
        suffix = path.suffix.lower()
        if suffix in UNPARSEABLE_CAPABILITY_SUFFIXES:
            raise ConfigError(f"cannot check {path.as_posix()}: convert {suffix} capabilities to .json or .toml")
        loader = CAPABILITY_LOADERS.get(suffix)
        if loader:
            out[rel.as_posix()] = _load_toml(path) if loader == "toml" else _load_json(path)
    return out


def _guarded(name, check, *args):
    """Run one check; a wrong-typed section becomes that check's failure instead of a crash."""
    try:
        return check(*args)
    except (ConfigError, TypeError, ValueError) as error:
        return _result(name, [str(error)])


def run(root, conf_path=None):
    root = Path(root)
    conf_path = Path(conf_path) if conf_path else root / TAURI_CONF
    tauri_dir = conf_path.parent
    try:
        shown = conf_path.resolve().relative_to(root.resolve()).as_posix()
    except ValueError:
        shown = conf_path.name
    report = {"config": shown, "checks": [], "ok": False}
    try:
        conf = _load_json(conf_path)
        package = _load_json(root / PACKAGE_JSON)
        cargo = _load_toml(root / CARGO_TOML)
        capabilities = _load_capabilities(tauri_dir)
        if not isinstance(conf, dict) or not isinstance(package, dict):
            raise ConfigError("tauri.conf.json and package.json must hold JSON objects")
    except ConfigError as error:
        report["checks"].append(_result("load", [str(error)]))
        return report
    report["checks"] = [
        _guarded("identity", check_identity, conf, package, cargo, tauri_dir),
        _guarded("icons", check_icons, conf, tauri_dir),
        _guarded("csp", check_csp, conf),
        _guarded("remote", check_remote, conf, capabilities),
        _guarded("updater", check_updater, conf, package, cargo, capabilities),
        _guarded("privacy", check_privacy, conf, package, cargo, capabilities),
    ]
    report["ok"] = all(c["ok"] for c in report["checks"])
    return report


def render_text(report):
    lines = [f"tauri bundle config: {report['config']}"]
    for check in report["checks"]:
        lines.append(f"  {'PASS' if check['ok'] else 'FAIL'}  {check['check']}")
        lines.extend(f"        - {p}" for p in check["problems"])
    lines.append("RESULT: " + ("PASS" if report["ok"] else "FAIL"))
    return "\n".join(lines)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--root", default=str(Path(__file__).resolve().parents[1]), help="repo root")
    parser.add_argument("--config", help="tauri.conf.json path (default <root>/desktop/src-tauri/tauri.conf.json)")
    parser.add_argument("--json", action="store_true", help="print the JSON report")
    args = parser.parse_args(argv)
    report = run(args.root, args.config)
    print(json.dumps(report, indent=2, sort_keys=True) if args.json else render_text(report))
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
