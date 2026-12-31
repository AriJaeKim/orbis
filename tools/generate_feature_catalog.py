"""Generate the Orbis feature catalog from sharded domain metadata and public source declarations."""
from collections import defaultdict
import json
from pathlib import Path
import re
import sys

if not __package__:
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tools import atlas_inventory, catalog_live_wired, feature_reality, generate_architecture_map as atlas

ROOT, OUTPUT = atlas.ROOT, atlas.ROOT / "docs/FEATURE_CATALOG.md"
DAEMON, DESKTOP = atlas.CRATES / "fw-daemon/src", atlas.ROOT / "desktop/src"
CATALOG_DIR = ROOT / "docs/catalog"
EXPECTED_DOMAIN_SHARDS = 16
codes, table = atlas.codes, atlas.table

PLATFORM = "Core Platform & Control Plane"
ROUTING = "Multi-Agent Orchestration & Routing"
ECONOMICS = "Token Economics, Meters & Pacing"
KNOWLEDGE = "RAG, Knowledge & Memory"
GOVERNANCE = "Governance, Safety & Review"
SECTIONS = (PLATFORM, ROUTING, ECONOMICS, KNOWLEDGE, GOVERNANCE)
VALID_STATUSES = feature_reality.STATUSES
SLUG_RE = re.compile(r"^[a-z0-9]+(?:-[a-z0-9]+)*$")
SHARD_REQUIRED = frozenset({"schema_version", "domain", "section", "order", "capabilities", "entries"})
SHARD_ALLOWED = SHARD_REQUIRED | {"source_modules"}
ENTRY_REQUIRED = frozenset({"id", "title", "status", "summary"})
ENTRY_ALLOWED = ENTRY_REQUIRED | {"wiring_checks", "wiring_mode", "requires", "render_mode"}
REQUIRES_ALLOWED = frozenset({"tools", "settings", "files", "tokens", "production_tokens", "web_assets", "dynamic_rag_tokens"})
OVERRIDE_ALLOWED = frozenset({"id", "reason", "status", "summary"})


def _nonempty_str(value, label):
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"{label}: expected a non-empty string")
    return value


def _rel_path(value, label):
    text = _nonempty_str(value, label)
    parts = Path(text).parts
    if (text.startswith(("/", "\\")) or "\\" in text or ".." in parts
            or Path(text).is_absolute() or bool(Path(text).drive) or (parts and ":" in parts[0])):
        raise ValueError(f"{label}: expected a repository-relative POSIX path, got {text!r}")
    return text


def _token_pairs(items, label):
    if not isinstance(items, list) or not items:
        raise ValueError(f"{label}: expected a non-empty list of [path, token] pairs")
    out = []
    for i, pair in enumerate(items):
        if not isinstance(pair, list) or len(pair) != 2:
            raise ValueError(f"{label}[{i}]: expected a 2-element [path, token] pair")
        out.append((_rel_path(pair[0], f"{label}[{i}][0]"), _nonempty_str(pair[1], f"{label}[{i}][1]")))
    return out


def load_sorted_json(path):
    """Load JSON while rejecting duplicate keys and unsorted object keys."""
    def checked_pairs(pairs):
        keys = [k for k, _ in pairs]
        if len(set(keys)) != len(keys):
            raise ValueError(f"{path.name}: duplicate JSON keys")
        if keys != sorted(keys):
            raise ValueError(f"{path.name}: JSON object keys must be deterministically sorted")
        return dict(pairs)

    try:
        data = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=checked_pairs)
    except (OSError, json.JSONDecodeError) as exc:
        raise ValueError(f"{path.name}: invalid JSON ({exc})") from exc
    if not isinstance(data, dict):
        raise ValueError(f"{path.name}: top-level JSON value must be an object")
    return data


def _validate_requires(raw, label):
    if not isinstance(raw, dict) or not raw:
        raise ValueError(f"{label}: expected a non-empty object")
    extra = set(raw) - REQUIRES_ALLOWED
    if extra:
        raise ValueError(f"{label}: unknown keys {sorted(extra)}")
    for key in ("tools", "settings", "dynamic_rag_tokens"):
        if key in raw:
            val = raw[key]
            if not isinstance(val, list) or not val or not all(isinstance(x, str) and x.strip() for x in val):
                raise ValueError(f"{label}.{key}: expected a non-empty list of strings")
    if "files" in raw:
        val = raw["files"]
        if not isinstance(val, list) or not val:
            raise ValueError(f"{label}.files: expected a non-empty list of paths")
        for i, item in enumerate(val):
            _rel_path(item, f"{label}.files[{i}]")
    for key in ("tokens", "production_tokens", "web_assets"):
        if key in raw:
            _token_pairs(raw[key], f"{label}.{key}")


def _validate_entry(entry, label, seen_ids=None):
    if not isinstance(entry, dict):
        raise ValueError(f"{label}: expected an object")
    missing, extra = ENTRY_REQUIRED - set(entry), set(entry) - ENTRY_ALLOWED
    if missing or extra:
        raise ValueError(f"{label}: invalid keys (missing={sorted(missing)}, extra={sorted(extra)})")
    entry_id = _nonempty_str(entry["id"], f"{label}.id")
    if not SLUG_RE.fullmatch(entry_id):
        raise ValueError(f"{label}.id: expected kebab-case slug, got {entry_id!r}")
    if seen_ids is not None:
        if entry_id in seen_ids:
            raise ValueError(f"Duplicate catalog entry ID {entry_id!r}")
        seen_ids.add(entry_id)
    _nonempty_str(entry["title"], f"{label}.title")
    if entry["status"] not in VALID_STATUSES:
        raise ValueError(f"{label}.status: invalid status {entry['status']!r}")
    summary = _nonempty_str(entry["summary"], f"{label}.summary")
    has_checks = "wiring_checks" in entry
    if has_checks:
        _token_pairs(entry["wiring_checks"], f"{label}.wiring_checks")
        if "{status}" not in summary:
            raise ValueError(f"{label}.summary: must include '{{status}}' when wiring_checks is set")
    elif "{status}" in summary:
        raise ValueError(f"{label}.summary: '{{status}}' requires wiring_checks")
    mode = entry.get("wiring_mode")
    if mode is not None and (not has_checks or mode not in ("raw", "production_compact")):
        raise ValueError(f"{label}.wiring_mode: invalid value {mode!r}")
    render_mode = entry.get("render_mode", "prose")
    if render_mode not in ("prose", "oss_gates"):
        raise ValueError(f"{label}.render_mode: invalid value {render_mode!r}")
    if render_mode == "oss_gates" and has_checks:
        raise ValueError(f"{label}.render_mode: 'oss_gates' cannot be combined with wiring_checks")
    if "requires" in entry:
        _validate_requires(entry["requires"], f"{label}.requires")


def _apply_overrides(overrides_dir, entry_index, root=ROOT):
    if not overrides_dir.is_dir():
        return
    seen_override_ids = set()
    for path in sorted(overrides_dir.glob("*.json")):
        doc = load_sorted_json(path)
        sv = doc.get("schema_version")
        if isinstance(sv, bool) or sv != 1 or set(doc) != {"schema_version", "overrides"} or not isinstance(doc["overrides"], list):
            raise ValueError(f"{path.name}: expected schema_version=1 and overrides list")
        for i, item in enumerate(doc["overrides"]):
            lbl = f"{path.name}:overrides[{i}]"
            if not isinstance(item, dict) or (set(item) - OVERRIDE_ALLOWED) or "id" not in item or "reason" not in item:
                raise ValueError(f"{lbl}: invalid override keys")
            target_id = _nonempty_str(item["id"], f"{lbl}.id")
            _nonempty_str(item["reason"], f"{lbl}.reason")
            if target_id not in entry_index:
                raise ValueError(f"{lbl}: unknown entry ID {target_id!r}")
            if target_id in seen_override_ids:
                raise ValueError(f"{lbl}: duplicate override for {target_id!r}")
            seen_override_ids.add(target_id)
            if "status" not in item and "summary" not in item:
                raise ValueError(f"{lbl}: override must set status or summary")
            entry = entry_index[target_id]
            if "status" in item:
                entry["status"] = item["status"]
            if "summary" in item:
                entry["summary"] = item["summary"]
            _validate_entry(entry, lbl)
            if item.get("status") == "Live & Wired":
                if target_id in catalog_live_wired.CLIENT_WIRING_SPECS:
                    catalog_live_wired.verify_client_wiring(target_id, root=root)
                elif "wiring_checks" in entry:
                    live_status = _eval_wiring(entry["wiring_checks"], entry.get("wiring_mode", "raw"), root=root)
                    if live_status != "Live & Wired":
                        raise ValueError(f"{lbl}: cannot promote {target_id!r} to Live & Wired without passing wiring_checks")
            if "status" in item:
                entry["_status_overridden"] = True


def load_catalog_shards(catalog_dir=CATALOG_DIR, expected_shards=EXPECTED_DOMAIN_SHARDS, root=ROOT):
    """Load, validate, and deterministically order all domain shards and optional overrides."""
    domains_dir = catalog_dir / "domains"
    if not domains_dir.is_dir():
        raise ValueError(f"Missing catalog domains directory: {domains_dir}")
    files = sorted(domains_dir.glob("*.json"))
    if expected_shards is not None and len(files) != expected_shards:
        raise ValueError(f"Expected {expected_shards} domain shards in {domains_dir}, found {len(files)}")
    shards, seen_ids, seen_prefixes, seen_orders = [], set(), {}, set()
    domains_by_section = {section: {} for section in SECTIONS}
    entry_index = {}
    for path in files:
        shard = load_sorted_json(path)
        missing = SHARD_REQUIRED - set(shard)
        extra = set(shard) - SHARD_ALLOWED
        if missing or extra:
            raise ValueError(f"{path.name}: invalid keys (missing={sorted(missing)}, extra={sorted(extra)})")
        sv = shard["schema_version"]
        if isinstance(sv, bool) or sv != 1:
            raise ValueError(f"{path.name}: unsupported schema_version {sv!r}")
        domain = _nonempty_str(shard["domain"], f"{path.name}.domain")
        if domain != path.stem or not SLUG_RE.fullmatch(domain):
            raise ValueError(f"{path.name}: domain {domain!r} must match kebab-case filename stem")
        section = shard["section"]
        if section not in SECTIONS:
            raise ValueError(f"{path.name}: unknown section {section!r}")
        order = shard["order"]
        if isinstance(order, bool) or not isinstance(order, int):
            raise ValueError(f"{path.name}: order must be an integer")
        if (section, order) in seen_orders:
            raise ValueError(f"{path.name}: duplicate order {order} in section {section!r}")
        seen_orders.add((section, order))
        caps = shard["capabilities"]
        if not isinstance(caps, dict) or not caps:
            raise ValueError(f"{path.name}: capabilities must be a non-empty object")
        for cap_label, prefixes in caps.items():
            _nonempty_str(cap_label, f"{path.name}.capabilities key")
            if cap_label in domains_by_section[section]:
                raise ValueError(f"{path.name}: duplicate capability {cap_label!r} in {section!r}")
            if not isinstance(prefixes, list) or not prefixes:
                raise ValueError(f"{path.name}: capability {cap_label!r} requires a non-empty prefix list")
            cleaned = []
            for prefix in prefixes:
                p = _nonempty_str(prefix, f"{path.name}.capabilities[{cap_label!r}]")
                if p in seen_prefixes:
                    raise ValueError(f"{path.name}: duplicate route prefix {p!r} (already in {seen_prefixes[p]})")
                seen_prefixes[p] = path.name
                cleaned.append(p)
            domains_by_section[section][cap_label] = cleaned
        modules = shard.get("source_modules", [])
        if not isinstance(modules, list):
            raise ValueError(f"{path.name}: source_modules must be a list of unique module stems")
        for i, mod in enumerate(modules):
            _rel_path(mod, f"{path.name}.source_modules[{i}]")
        if len(set(modules)) != len(modules):
            raise ValueError(f"{path.name}: source_modules must be a list of unique module stems")
        entries = shard["entries"]
        if not isinstance(entries, list) or not entries:
            raise ValueError(f"{path.name}: entries must be a non-empty list")
        validated_entries = []
        for i, raw_entry in enumerate(entries):
            _validate_entry(raw_entry, f"{path.name}:entries[{i}]", seen_ids)
            copy = dict(raw_entry)
            validated_entries.append(copy)
            entry_index[copy["id"]] = copy
        shards.append({**shard, "entries": validated_entries, "source_modules": modules})
    _apply_overrides(catalog_dir / "overrides", entry_index, root=root)
    shards.sort(key=lambda s: (SECTIONS.index(s["section"]), s["order"], s["domain"]))
    return shards, domains_by_section


def capabilities(paths, domains_by_section):
    index = {prefix: (heading, label) for heading, groups in domains_by_section.items()
             for label, prefixes in groups.items() for prefix in prefixes}
    rows = defaultdict(list)
    for path in sorted(paths):
        topic = path.split("/", 2)[2].rstrip("/")
        while topic and topic not in index:
            topic = topic.rpartition("/")[0]
        rows[index.get(topic, ("Other API surfaces", path.split("/")[2]))].append(path)
    for heading in [*SECTIONS, "Other API surfaces"]:
        entries = [[label, codes(routes)] for (domain, label), routes in rows.items() if domain == heading]
        if entries:
            yield heading, table(["Capability", "API entry points"], sorted(entries))


def declarations():
    harness = atlas.production(atlas.CRATES / "fw-core/src/harness_adapter.rs")
    kinds = harness.split("pub enum HarnessKind {", 1)[1].split("}", 1)[0]
    packs = atlas.production(DAEMON / "packs.rs").split("const STARTERS:", 1)[1].split("];", 1)[0]
    pacing = atlas.production(DAEMON / "toggles/providers.rs")
    modes = json.loads(atlas.read(ROOT / "docs/openapi.v1.json"))["components"]["schemas"]["ProviderPacingMode"]["enum"]
    daemon = re.search(r"fn validate_pacing_mode\b[^{]*\{([^}]*)", pacing)[1]
    desktop_src = re.search(r"const PACING_MODES: PacingMode\[\] = ([^;]+);", atlas.read(DESKTOP / "registry.ts"))[1]
    if "ProviderPacingMode" not in daemon or "PACING_MODE_CATALOG" not in desktop_src:
        raise ValueError("Desktop pacing choices differ from the daemon write route")
    return {
        "Built-in harness adapters": re.findall(r"(?m)^\s*(\w+),", kinds),
        "Starter packs": re.findall(r'\(\s*"([\w-]+)"', packs),
        "Provider pacing modes accepted by Desktop and the daemon write route": modes,
    }


def _dynamic_rag_source():
    files = [DAEMON / "dynamic_rag.rs", *sorted((DAEMON / "dynamic_rag").glob("*.rs"))]
    return "\n".join(atlas.production(p) for p in files if p.is_file())


def _requires_met(req, settings, tools, dynamic_source):
    return not req or (
        set(req.get("tools", ())) <= tools
        and all(label in settings for label in req.get("settings", ()))
        and all((ROOT / rel).is_file() for rel in req.get("files", ()))
        and all(tok in atlas.read(ROOT / rel) for rel, tok in req.get("tokens", ()))
        and all(tok in atlas.production(ROOT / rel) for rel, tok in req.get("production_tokens", ()))
        and all(tok in atlas.web_asset(asset) for asset, tok in req.get("web_assets", ()))
        and all(tok in dynamic_source for tok in req.get("dynamic_rag_tokens", ()))
    )


def _eval_wiring(checks, mode, root=ROOT):
    reader = (lambda rel: "".join(atlas.production(root / rel).split())) if mode == "production_compact" else (lambda rel: atlas.read(root / rel))
    return "Live & Wired" if all(tok in reader(rel) for rel, tok in checks) else "Partially Wired / Drifted"


def evidence(shards, settings, tools):
    details = defaultdict(list)
    dynamic_source = _dynamic_rag_source()
    section_modules = defaultdict(list)
    for shard in shards:
        section = shard["section"]
        section_modules[section].extend(shard["source_modules"])
        for entry in shard["entries"]:
            if not _requires_met(entry.get("requires"), settings, tools, dynamic_source):
                continue
            if entry.get("render_mode") == "oss_gates":
                gates = sorted(p.stem for p in (ROOT / "tests").glob("test_oss_*.py"))
                if gates:
                    prefix = f"**{entry['title']}** · {entry['status']}. " if entry.get("_status_overridden") else ""
                    details[section].append(f"{prefix}{entry['summary']} · {codes(gates)}")
                continue
            summary = entry["summary"]
            if entry.get("status") == "Live & Wired" and entry["id"] in catalog_live_wired.CLIENT_WIRING_SPECS:
                catalog_live_wired.verify_client_wiring(entry["id"])
            if entry.get("_status_overridden"):
                summary = summary.replace("{status}", entry["status"]) if "{status}" in summary else f"**{entry['title']}** · {entry['status']}. {summary}"
            elif "wiring_checks" in entry:
                summary = summary.replace("{status}", _eval_wiring(entry["wiring_checks"], entry.get("wiring_mode", "raw")))
            details[section].append(summary)
    for label, values in declarations().items():
        if not values:
            raise ValueError(f"Missing source declarations for {label}")
        group = ECONOMICS if "pacing" in label else ROUTING
        details[group].append(f"{label} · {codes(values)}")
    for section, modules in section_modules.items():
        links = [f"[{m}](../rust/crates/fw-daemon/src/{m}.rs)" for m in modules if (DAEMON / f"{m}.rs").is_file()]
        if links:
            details[section].append("Source · " + ", ".join(links))
    return details


def settings_rows(labels):
    categories = {
        "Appearance & layout": "theme|background|wallpaper|color|avatar|style|size|layout|drawer|ring|display",
        "Automation & governance": "hook|loop|review|delegation|visibility|policy|safety",
        "Providers & routing": "provider|harness|model|routing|core|pack|rag|engine|subscription|compute",
        "Connections & operations": "connect|phone|t3|diagnostic|license|inspector|import|operator",
    }
    groups = defaultdict(list)
    for label in labels:
        category = next((k for k, pattern in categories.items() if re.search(pattern, label, re.I)),
                        "General & experience")
        groups[category].append(label)
    return [[k, codes(v)] for k, v in sorted(groups.items())]


def desktop():
    labels = list(atlas_inventory.desktop_view_ids(atlas.read(DESKTOP / "routeRegistry.tsx")).values())
    groups = defaultdict(list)
    for path in sorted(DESKTOP.rglob("*.tsx"), key=lambda p: p.as_posix()):
        if (re.fullmatch(r"[A-Za-z]\w*", path.stem) and path.stem != "main"
                and "__tests__" not in path.parts and not path.name.endswith(".test.tsx")):
            groups[path.parent.relative_to(DESKTOP).as_posix()].append(path.stem)
    return labels, groups


def desktop_panels(components):
    registry = atlas.read(DESKTOP / "panelWorkbench/panelRegistry.tsx")
    block = registry.split("export const WORKBENCH_PANELS:", 1)[1].split("];", 1)[0]
    registered = set(re.findall(r'import\("\./([A-Z]\w*)"\)', block))
    return sorted({name for group in components.values() for name in group
                   if (name[0].isupper() and name.endswith("Panel")) or name in registered})


def mobile():
    rows = []
    for build in sorted((ROOT / "android").glob("**/build*apk.py")):
        manifest = build.with_name("AndroidManifest.xml")
        if manifest.is_file():
            package = re.search(r'package="([\w.]+)"', atlas.read(manifest))[1]
            rows.append(["Android APK", f"`{package}`", f"`{build.relative_to(ROOT).as_posix()}`"])
    rows.append(["iOS WebView shell", "SwiftUI with WKWebView", "`ios/FleetWatchApp/Sources/FleetWatchApp.swift`"])
    app = atlas.read(ROOT / "mobile/src/App.tsx")
    screens = sorted(set(re.findall(r'import .*? from [\'"]\./screens/(\w+)[\'"]', app)))
    rows.append(["Mobile Expo", codes(screens), "`mobile/src/App.tsx`"])
    return table(["Shell", "Package or screens", "Entry point"], rows)


def suites():
    patterns = {
        "Python": "tests/**/test_*.py",
        "Web": "tests/*.test.*",
        "Android web settings": "tests/fw_android/*.test.js",
        "Rust integration": "rust/crates/*/tests/*.rs",
        "Desktop": "desktop/src/**/*.test.*",
        "Mobile": "mobile/tests/*.test.*",
        "Android Java": "android/*/test/**/*Test.java",
        "Android JS": "android/*/test/*.test.js",
    }
    return [[name, f"`{pattern}`"] for name, pattern in patterns.items()]


def render():
    shards, domains_by_section = load_catalog_shards()
    crates = [row[0] for row in atlas.workspace_rows()]
    operations = atlas.route_operations()
    families = atlas.route_groups(operations)
    paths = {p for group in families.values() for p in group}
    modules = atlas.tool_groups()
    tools = {t for group in modules.values() for t in group}
    commands = atlas.cli_commands()
    tabs, settings, _, _ = atlas.web_inventory()
    views, components = desktop()
    registry = atlas.read(DESKTOP / "routeRegistry.tsx")
    destinations = registry.partition("export const DESTINATIONS = [")[2].partition("] as const")[0]
    navigation = re.findall(r'label:\s*"([^"]+)"', destinations)
    if not navigation:
        raise ValueError("Desktop destinations missing from route registry")
    panels = desktop_panels(components)
    tests = suites()
    matrix, gaps, signals, advisories = feature_reality.classify(
        families, modules, commands, tabs, settings, views, panels)
    counts = {
        "Workspace crates": len(crates),
        "API route families": len(families),
        "API paths": len(paths),
        "API operations (excluding HEAD)": len(operations),
        "MCP tools": len(tools),
        "CLI commands": len(commands),
        "Web tabs": len(tabs),
        "Settings groups": len(settings),
        "Tauri commands": len(matrix["Tauri commands"]),
        "Desktop views": len(views),
        "Desktop panels": len(panels),
        "Hook modes": len(matrix[feature_reality.HOOK_SURFACE]),
        "Curated loops": len(matrix[feature_reality.LOOP_SURFACE]),
        "Mobile shells and screens": len(matrix["Mobile shells and screens"]),
        "Daemon stores (registered)": len(atlas.daemon_stores()),
    }
    sections = [
        "# Orbis Feature Catalog",
        "Generated from repository source and the 16 domain shards under `docs/catalog/domains/`. "
        "Some capabilities depend on build flags, configuration or access. "
        "See the [Architecture Map](ARCHITECTURE_MAP.md) for dispatch, storage and system topology.",
        "## Executive Feature Summary",
        table(["Surface", "Count"], [[name, str(n)] for name, n in counts.items()]),
        "Workspace · " + codes(crates),
        "Route families follow the architecture map. Each namespace groups single-segment paths under "
        "`(root)`. Braces mark dynamic path segments. Each method and path pair counts once. The tables below group paths by task.",
        feature_reality.scorecard(matrix, gaps, signals, advisories),
    ]
    notes = evidence(shards, settings, tools)
    for heading, routes in capabilities(paths, domains_by_section):
        sections.extend(["## " + heading, routes, *notes[heading]])
        if heading == GOVERNANCE:
            sections.extend([
                "### Test suites",
                table(["Suite", "Discovery"], tests),
                "Discovery patterns cover standalone test suites; inline Rust tests run under `cargo test`.",
            ])
    sections.extend([
        "## Client Surfaces",
        "### Web tabs & Settings groups",
        "Home, Chats, Work, Fleet and Usage share navigation with Desktop. Settings opens from the header. "
        "Legacy links to Project and Monitor open Work and Usage. Constellation opens Orbit under Fleet.",
        "Tab IDs · " + codes(tabs),
        table(["Catalog category", "Settings labels"], settings_rows(settings)),
        "### Desktop Tauri views, panels & components",
        "Navigation · " + codes(navigation),
        "The desktop view inventory counts legacy views separately from navigation destinations.",
        f"Tauri IPC · {len(matrix['Tauri commands'])} registered `#[tauri::command]` handlers (see [Architecture Map](ARCHITECTURE_MAP.md)).",
        "Panels are `*Panel` components plus direct `WORKBENCH_PANELS` entries (`TurnEvents`, `AccountWatch`). Paths are relative to `desktop/src`.",
        table(["Folder", "TSX components"], [[k, codes(v)] for k, v in components.items()]),
        "### Android APK, iOS WebView shell & Expo Mobile", mobile(),
        "### `fleet-watch` commands", codes(commands),
        "### `fw-mcp` tools by capability",
        "Configuration-gated capabilities: collab tools and roster_status require --collab-file; "
        "lesson tools require coach config (plus --agent for lesson_propose and lesson_verify); "
        "PR and CI tools require pr_watch; mcp_server_update and team_gate honor daemon switches.",
        table(["Capability", "Tool names"], [
            [module.split(".")[0].removesuffix("_tools").replace("_", " ").title(), codes(names)]
            for module, names in modules.items()]),
        """## How Continuous Updates Work

Edit the owning domain shard under `docs/catalog/domains/` (or add an override under
`docs/catalog/overrides/`), then recompile from the repository root.

```sh
python -I -B -X utf8 tools/generate_feature_catalog.py
python -I -B -X utf8 tools/generate_feature_catalog.py --check
```

Python test discovery checks the committed bytes and validates all 16 domain shards.
Update the shared scanners when declaration formats change. New route topics appear under
Other API surfaces until assigned to a domain shard.

For a daily scheduler, use `--out <registered-root>/docs/FEATURE_CATALOG.md` and verify that
path with `--check --out`. The next enabled RAG sync indexes changed Markdown.""",
    ])
    return "\n\n".join(sections) + "\n"


if __name__ == "__main__":
    sys.exit(atlas.generate(render, OUTPUT, "Feature catalog", __doc__))
