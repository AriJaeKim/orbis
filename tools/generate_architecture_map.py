"""Build the Orbis source atlas using public identifiers and relative paths only."""
import argparse
from collections import defaultdict
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
if not __package__:
    sys.path.insert(0, str(ROOT))
from tools import atlas_inventory, atlas_output, atlas_sources, daemon_routes
from tools.atlas_sources import lazy_assets, web_assets

CRATES = ROOT / "rust/crates"
OUTPUT = ROOT / "docs/ARCHITECTURE_MAP.md"
FRAGMENTS_DIR = ROOT / "docs/fragments/architecture_map"
STATIC_FRAGMENTS = ("01-topology.md", "08-test-suites.md", "09-continuous-updates.md")
EMBEDDED_FRAGMENTS = ("static/03-typed-v1-payloads.md", "static/07-rag-notes.md")
AUTHORED = STATIC_FRAGMENTS + EMBEDDED_FRAGMENTS
MAP_HEADER = (
    "# Orbis Application Architecture Map\n\n"
    "Generated from repository source and `docs/fragments/architecture_map/`. "
    "Edit `tools/generate_architecture_map.py` or a static fragment and regenerate.\n"
    "See the [Feature Catalog](FEATURE_CATALOG.md) for capabilities and "
    "[Architecture](ARCHITECTURE.md) for design context."
)
ROUTE_LITERAL = r'"(/(?:api|v1)/[a-z0-9_/-]+)"'
ROUTE_CONSTANT = r'const (\w+):\s*&str\s*=\s*' + ROUTE_LITERAL
WEBHOOK_PREFIXES = {"V1_HOOKS_PREFIX"}


def read(path):
    text = path.read_text(encoding="utf-8")
    # The daemon serves the page with its partials joined, so every consumer reads that.
    return atlas_sources.expand_html_parts(path.parent, text) if path.suffix == ".html" else text


def codes(items):
    return ", ".join(f"`{item}`" for item in items)


def table(header, rows):
    return "\n".join(["| " + " | ".join(row) + " |"
                      for row in [header, ["---"] * len(header), *rows]])


def workspace_rows():
    # Only the literal members array and target tables used by this workspace.
    manifest = read(ROOT / "rust/Cargo.toml")
    members = re.search(r"(?ms)^members\s*=\s*\[(.*?)\]", manifest)[1]
    rows = []
    for member in sorted(re.findall(r'"crates/([\w-]+)"', members)):
        crate = CRATES / member
        cargo = read(crate / "Cargo.toml")
        name = re.search(r'(?m)^name\s*=\s*"([\w-]+)"', cargo)[1]
        targets = []
        for kind, entry in (("lib", "lib"), ("bin", "main")):
            sections = re.findall(r"(?ms)^\[+" + kind + r"\]+\s*(.*?)(?=^\[|\Z)", cargo)
            if not sections and (crate / f"src/{entry}.rs").exists():
                sections = [""]
            for section in sections:
                target = re.search(r'name\s*=\s*"([\w-]+)"', section)
                default = name.replace("-", "_") if kind == "lib" else name
                targets.append(kind + " " + (target[1] if target else default))
        rows.append([name, codes(targets), codes(atlas_sources.crate_entry_points(crate))])
    return rows


def workspace():
    return table(["Crate", "Targets", "Entry points"], workspace_rows())


def production(path):
    return re.split(r"(?m)^(?:pub\(crate\) )?mod tests\s*\{", read(path), maxsplit=1)[0]


def routing_source(daemon):
    source = daemon("http")
    for module in (
        "resource_lookup", "method_policy", "route_pipeline", "interaction_routes", "preflighted_dispatch",
        "preflighted_data",
        "live_rag_routes", "prompt_routes", "web_delivery", "workspace_routes",
    ):
        if f"mod {module};" in source:
            source += "\n" + daemon("http/" + module)
    return source


def route_operations():
    src = CRATES / "fw-daemon/src"
    http = routing_source(lambda name: daemon_routes.rust(src / f"{name}.rs"))
    return daemon_routes.operations(src, http)


def route_groups(operations=None):
    if operations is None:
        operations = route_operations()
    groups = defaultdict(list)
    for path in sorted({p for _, p in operations}):
        _, family, topic, *tail = path.split("/")
        groups[f"/{family}/" + (topic if tail else "(root)")].append(path)
    return groups


def webhook_formats():
    """Prefixes consumed by the URL redactor, independent of HTTP dispatch."""
    source = production(CRATES / "fw-daemon/src/webhook_triggers.rs")
    return sorted(path for key, path in re.findall(ROUTE_CONSTANT, source) if key in WEBHOOK_PREFIXES)


def routes():
    operations = route_operations()
    groups = route_groups(operations)
    methods = defaultdict(list)
    for method, path in sorted(operations):
        methods[path].append(method)
    summary = (f"**{len(groups)} API families / {len(methods)} paths / {len(operations)} operations**. "
               "Each operation pairs a method with a path template. HEAD is excluded. "
               "Single-segment paths share the namespace's root family.")
    rows = [[family, f"`{path}`", ", ".join(methods[path])]
            for family in sorted(groups) for path in groups[family]]
    return summary + "\n\n" + table(["Family", "Path", "Methods"], rows)


def tool_groups():
    groups = {}
    for path in sorted((CRATES / "fw-mcp/src/tools").glob("*.rs")):
        source = production(path)
        descriptors = path.with_suffix("") / "descriptors.rs"
        if descriptors.is_file():
            source += "\n" + production(descriptors)
        constants = dict(re.findall(r'const (\w+):\s*&str\s*=\s*"([a-z_0-9]+)"', source))
        names = set(re.findall(r'(?:"name":\s*|descriptor\(\s*)"([a-z_0-9]+)"', source))
        names.update(constants[k] for k in re.findall(r'"name":\s*(\w+)', source) if k in constants)
        names.update(constants[k] for k in re.findall(r"\b(?:watch|unwatch)\(([A-Z_]+)", source) if k in constants)
        for block in re.findall(r"const NAMES:.*?=\s*&\[(.*?)\]", source, re.S):
            names.update(re.findall(r'"([a-z_0-9]+)"', block))
        if names:
            groups[path.name] = sorted(names)
    return groups


def tools():
    rows = [[module, codes(names)] for module, names in tool_groups().items()]
    return table(["Module under fw-mcp/src/tools", "Tools (some configuration-dependent)"], rows)


def cli_commands():
    cli = production(CRATES / "fw-cli/src/lib.rs").split("match args[0].as_str() {", 1)[1]
    return re.findall(r'(?m)^        "([a-z-]+)" =>', cli.split("other =>", 1)[0])


def commands():
    commands = cli_commands()
    rows = [["fleet-watch", "fw-cli/src/main.rs → lib.rs", codes(commands)]]
    for name in ("fw-daemon", "fw-mcp"):
        entry = f"{name}/src/main.rs"
        flags = sorted(set(re.findall(r'"(--[a-z-]+)"', production(CRATES / entry))))
        rows.append([name, entry, codes(flags)])
    clients, modes = atlas_inventory.hook_shim_summary(CRATES, production)
    rows.append(["fw-hook-shim", "fw-hooks/src/main.rs → registry.rs",
                 f"clients: {codes(clients)}; `--module`: {codes(modes)}"])
    rows.append(["fw-golden", "fw-daemon/src/bin/fw-golden.rs", "`golden::main`"])
    rows.append(["fw-golden-worker", "fw-daemon/src/bin/fw-golden-worker.rs", "`golden::worker_main`"])
    return table(["Binary", "Under rust/crates", "Commands or options"], rows)


def dynamic_assets(page):
    return atlas_sources.dynamic_assets(ROOT, page)


def web_asset(path):
    return atlas_sources.read_web_asset(ROOT, path)


def asset_settings(line):
    return atlas_sources.asset_settings(ROOT, line)


def web_inventory():
    return atlas_sources.WebAssetReader(ROOT).web_inventory()


def web():
    reader = atlas_sources.WebAssetReader(ROOT)  # one reader so each script is read once per render
    page = read(ROOT / "web/index.html")
    tabs, settings, scripts, contracts = reader.web_inventory(page)
    on_demand = (codes(lazy_assets(page)) + ' · each is a `rel="lazy-script"` link that `window.fwLoadScript(id)` runs once.')
    if dyn := reader.dynamic_assets(page):
        on_demand += "\n\nDynamic ES module imports: " + codes(dyn) + "."
    return "\n\n".join([
        "Tab IDs (Settings opens from the header, Orbit from Fleet) · " + codes(tabs),
        "### Dashboard assets in document order",
        "\n".join(f"- `{asset}`" for asset in web_assets(page)),
        "### Named scripts",
        table(["Script ID", "Direct window assignments"], scripts),
        "### Scripts loaded on demand",
        on_demand,
        "### Settings groups",
        "Settings groups in document order.",
        table(["Label"], [[k] for k in settings]),
        "### Global contracts",
        "Direct assignments across all scripts, including anonymous blocks. Prefix each with `window.`.",
        "\n".join(f"- `{name}`" for name in contracts)])


def daemon_stores():
    return atlas_inventory.daemon_stores(CRATES, production)


def storage_table_sorted():
    rows = [
        [f"`{path}`", scope, authority, f"`{owner}`"]
        for _, path, scope, authority, owner in sorted(
            daemon_stores(), key=lambda row: (row[1], row[2], row[3], row[4])
        )
    ]
    return table(["Path (from `store_registry.rs`)", "Root scope", "Authority", "Owner module"], rows)


def authored_fragments(directory):
    # An output-only directory inherits the whole canonical set. Never mix two sets.
    if directory != FRAGMENTS_DIR and not any((directory / name).exists() for name in AUTHORED):
        directory = FRAGMENTS_DIR
    parts = {}
    for name in AUTHORED:
        path = directory / name
        if not path.is_file():
            raise ValueError(f"Incomplete architecture map sources, missing {path}")
        body = read(path).strip()
        if not body:
            raise ValueError(f"Empty architecture map source {path}")
        parts[name] = body
    return parts


def generated_fragments(authored=None):
    if authored is None:
        authored = authored_fragments(FRAGMENTS_DIR)
    desktop = ROOT / "desktop/src"
    folders = sorted(p.name for p in desktop.iterdir() if p.is_dir() and re.fullmatch(r"[\w-]+", p.name) and p.name != "__pycache__")
    builds = sorted(p.relative_to(ROOT).as_posix() for p in (ROOT / "android").glob("**/build*apk.py")
                    if re.fullmatch(r"android/(?:[\w-]+/)*build\w*apk\.py", p.relative_to(ROOT).as_posix()))
    tauri_total, tauri_parts, panel_route_count = atlas_inventory.tauri_ipc_summary(ROOT, production)
    stores_md = storage_table_sorted()
    return {
        "02-workspace.md": (
            "## Rust Workspace Crates & Binaries\n\n"
            "Paths are relative to each `rust/crates/<crate>/src/`.\n\n"
            f"{workspace()}\n"
        ),
        "03-http-api.md": f"""## Daemon HTTP API Surface

Start at `fw-daemon/src/http.rs` for dispatch and `web_host_routes.rs` for web handlers.
The table follows `http/resource_lookup.rs`, `http/method_policy.rs`, browser auth and the
desktop, experiment, model drift, review profile and custom core handlers. It covers
the /v1 namespace, including aliases. Braces mark dynamic segments.
Non-/v1 delivery routes in `http/resource_lookup.rs` and `http/web_delivery.rs` serve `GET /`
(and SPA fallback), `GET /assets/{{path}}`, `GET /vendor/three/{{name}}`, `GET /apk/download`,
`GET /apk/download/{{filename}}`, `GET /apk/manifest.json` and `GET /healthz`.
The typed OpenAPI contract covers a subset of these operations.
Webhook URL redaction in `webhook_triggers.rs` recognizes {", ".join(webhook_formats())}.
These formats are listed separately from HTTP dispatch.
Check each handler for access rules and accepted parameter values.
`GET /v1/events/stream` and `GET /v1/prompt/trace` (`Accept: text/event-stream` or `?stream=true`)
use server-sent events (SSE). WebSocket references in the web host concern upstream connections.

{routes()}

{authored["static/03-typed-v1-payloads.md"]}
""",
        "04-cli-mcp.md": f"## CLI & MCP Surface\n\n{commands()}\n\n{tools()}\n",
        "05-web-ui.md": f"""## Web UI Architecture

Search `web/index.html` and `web/partials/` by script ID or setting label.
`web/index.html` holds the page shell and script tags. Its `<!--#part partials/...-->` lines name the markup files, which the
daemon joins in place (`web_host_routes/web_ui/index_variants.rs`). Keep them and `web_ui/embedded_partials.rs` in step.
Large scripts and styles are bundles under `web/assets/bundles/`. A bundle either holds its code or lists `#part` files.
The daemon joins the parts in list order (`web_host_routes/web_ui/bundles.rs`). Parts are fragments that share one scope, so
they do not run alone. Keep the list and `web_ui/embedded_bundles.rs` in the same order.

{web()}
""",
        "06-desktop-mobile.md": f"""## Desktop (Tauri) & Android/Mobile Shells

- Desktop starts at `desktop/src/main.tsx` → `App.tsx`. Top-level directories include {codes(folders)}.
- Native entry at `desktop/src-tauri/src/main.rs`. Follow `lib.rs` and `daemon_client.rs` for daemon calls.
- Tauri IPC registers {tauri_total} `#[tauri::command]` handlers across {", ".join(tauri_parts)}, plus `panel_ipc.rs` (`daemon_panel_request`, {panel_route_count} allowlisted `PANEL_ROUTES`).
- Android APK build entrypoints include {codes(builds)}. Each shell has its own AndroidManifest.xml.
- The iOS WebView shell starts at `ios/FleetWatchApp/Sources/FleetWatchApp.swift` and embeds the web UI in WKWebView.
- Expo Mobile starts at `mobile/index.ts` → `mobile/src/App.tsx`. Build profiles live in `mobile/eas.json`.
""",
        "07-rag-storage.md": f"""## RAG & Storage Architecture

Registered daemon stores from `rust/crates/fw-daemon/src/store_registry.rs`.
`state_dir` paths are relative to the daemon state directory. External paths use roots such as
`<parent>`, `<fw>`, `<skill>`, `<spill-dir>`, `<home>`, `<t3>` or a configured cleanup `<pool>`.
Unregistered SQLite stores (`index/symbols.sqlite3`,
`index/vectors/*.vectors.sqlite3`, `lessons/lessons.sqlite3`) and legacy JSON seams remain tracked in
`rust/store-policy/legacy.json`.

{stores_md}

{authored["static/07-rag-notes.md"]}
""",
    }


def section_fragments(fragments_dir=FRAGMENTS_DIR):
    authored = authored_fragments(fragments_dir)
    parts = {name: authored[name] for name in STATIC_FRAGMENTS}
    parts.update(generated_fragments(authored))
    return sorted((name, body.strip() + "\n") for name, body in parts.items())


def assemble_map(fragments):
    return MAP_HEADER + "\n\n" + "\n\n".join(body.strip() for _, body in fragments) + "\n"


def render(fragments_dir=FRAGMENTS_DIR):
    return assemble_map(section_fragments(fragments_dir))


def check_outputs(outputs, out, title):
    for path, data in outputs.items():
        label = title if path == out else f"{title} fragment"
        if not path.is_file():
            print(f"{label} missing at {path}. Run the generator.", file=sys.stderr)
            return 1
        old = path.read_bytes()
        if old != data:
            line = next((n for n, (a, b) in enumerate(zip(old.splitlines(True), data.splitlines(True)), 1)
                         if a != b), min(len(old.splitlines()), len(data.splitlines())) + 1)
            print(f"{label} drift at line {line} in {path} ({len(old)} → {len(data)} bytes). Regenerate.",
                  file=sys.stderr)
            return 1
    return 0


def generate(render, output, title, description, *, fragments_dir=None):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--strict", action="store_true", help="Exact byte check (also the default for --check)")
    if fragments_dir is not None:
        parser.add_argument("--fragments-dir", type=Path,
                            help="Custom directories require --out. Supply all five authored files to override sources.")
    args = parser.parse_args()
    target = getattr(args, "fragments_dir", None)
    outputs = {}
    try:
        if args.out is None:
            if target is not None and target.resolve() != fragments_dir.resolve():
                parser.error("A custom --fragments-dir requires --out")
            args.out = output
        out = args.out.resolve()
        if target is None and out == output.resolve():
            target = fragments_dir
        roots = {FRAGMENTS_DIR} if target is None else {FRAGMENTS_DIR, target}
        sources = {(root / name).resolve() for root in roots for name in AUTHORED}
        if out in sources:
            raise ValueError("Map output must be separate from its fragments")
        if target is not None:
            sections = section_fragments(target)
            outputs = {target / name: body.encode("utf-8") for name, body in sections
                       if name not in STATIC_FRAGMENTS}
            if {path.resolve() for path in outputs} & (sources | {out}):
                raise ValueError("Generated fragments must be separate from the map and authored sources")
            data = assemble_map(sections)
        else:
            data = render()
        outputs[args.out] = data.encode("utf-8")
        with atlas_output.output_lock():
            if args.check or args.strict:
                return check_outputs(outputs, args.out, title)
            atlas_output.publish(outputs)
    except (OSError, ValueError) as error:
        print(f"{title} generation failed: {error}", file=sys.stderr)
        return 1
    return 0


def main():
    return generate(render, OUTPUT, "Architecture map", __doc__, fragments_dir=FRAGMENTS_DIR)


if __name__ == "__main__":
    sys.exit(main())
