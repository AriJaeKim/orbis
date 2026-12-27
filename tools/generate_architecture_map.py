"""Build the Orbis source atlas using public identifiers and relative paths only."""
import argparse
from collections import defaultdict
import html
from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
if not __package__:
    sys.path.insert(0, str(ROOT))
from tools import atlas_inventory, daemon_routes

CRATES = ROOT / "rust/crates"
OUTPUT = ROOT / "docs/ARCHITECTURE_MAP.md"
ROUTE_LITERAL = r'"(/(?:api|v1)/[a-z0-9_/-]+)"'
ROUTE_CONSTANT = r'const (\w+):\s*&str\s*=\s*' + ROUTE_LITERAL
WEBHOOK_PREFIXES = {"V1_HOOKS_PREFIX"}


def read(path):
    return path.read_text(encoding="utf-8")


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
        src = crate / "src"
        files = sorted(
            p.relative_to(src).as_posix()
            for p in src.rglob("*.rs")
            if re.fullmatch(r"[\w/-]+\.rs", p.relative_to(src).as_posix())
        )
        file_set = set(files)
        entry_points = [k for k in ("lib.rs", "main.rs") if k in file_set]
        entry_points.extend(k for k in files if k.startswith("bin/"))
        rows.append([name, codes(targets), str(len(files) - len({"lib.rs", "main.rs"} & file_set)),
                     codes(entry_points)])
    return rows


def workspace():
    return table(["Crate", "Targets", "Module files", "Entry points"], workspace_rows())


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
                 f"clients: {codes(clients)}; `--module` ({len(modes)}): {codes(modes)}"])
    rows.append(["fw-golden", "fw-daemon/src/bin/fw-golden.rs", "`golden::main`"])
    rows.append(["fw-golden-worker", "fw-daemon/src/bin/fw-golden-worker.rs", "`golden::worker_main`"])
    return table(["Binary", "Under rust/crates", "Commands or options"], rows)


def web_assets(page):
    return re.findall(r'<script\b[^>]*src="/?(assets/(?:[\w-]+/)*[\w.-]+\.js)"', page)


def lazy_assets(page):
    """Scripts that `fwLoadScript` runs when a view first needs them."""
    return re.findall(r'<link\b[^>]*rel="lazy-script" href="/(assets/(?:[\w-]+/)*[\w.-]+\.js)"', page)


def dynamic_assets(page):
    """ES modules loaded via dynamic `import("/assets/...")` from dashboard assets."""
    found = []
    for path in web_assets(page) + lazy_assets(page):
        for target in re.findall(r'import\(\s*["\']/(assets/(?:[\w-]+/)*[\w.-]+\.js)["\']\s*\)', web_asset(path)):
            if "/generated/" not in target and target not in found:
                found.append(target)
    return found


def web_asset(path):
    """Read a dashboard script. A bundle that lists parts is returned joined, as the daemon serves it."""
    source = read(ROOT / "web" / path)
    parts = re.findall(r"(?m)^//#part ([\w./-]+)$", source) if path.startswith("assets/bundles/") else []
    return "".join(read(ROOT / "web/assets/bundles" / part) for part in parts) or source


def setting_label(line):
    match = re.search(r'class="setting-group-label"[^>]*>([^<]+)<', line)
    if not match:
        match = re.search(r'el\("div", (?:\{ class: )?"setting-group-label", '
                          r'(?:style: "[^"]*" \}, \[)?"([^"]+)"', line)
    if not match:
        match = re.search(r'(?:el|make)\("(?:div|summary)", "([^"]+)", "setting-group-label"\)', line)
    if match:
        value = html.unescape(match[1]).strip()
        if re.fullmatch(r"[\w &+()/,-]{1,80}", value):
            return value
    return None


def asset_settings(line):
    """Keep a generated group's evidence inside the script that defines it."""
    for path in web_assets(line):
        content = web_asset(path)
        if "setting-group-label" not in content:
            continue
        lines = content.splitlines()
        starts = [(i, label) for i, row in enumerate(lines) if (label := setting_label(row))]
        for index, (i, label) in enumerate(starts):
            end = starts[index + 1][0] if index + 1 < len(starts) else len(lines)
            yield label, (lines[i - 1] if i else "", "\n".join(lines[i:end]))


def _clean_heading(raw):
    value = html.unescape(raw).strip()
    return value if re.fullmatch(r"[\w &+()/,-]{1,80}", value) else None


def _fold_has_label(lines, start):
    """A leading label in the fold body takes precedence over the summary."""
    in_comment = False
    for index in range(start, len(lines)):
        row = lines[index].strip()
        while in_comment or row.startswith("<!--"):
            _, end, row = row.partition("-->")
            in_comment = not end
            if in_comment:
                break
            row = row.lstrip()
        if row and row != '<div class="settings-fold-body">':
            return setting_label(row) is not None
    return False


def web_inventory():
    page = read(ROOT / "web/index.html")
    lines = page.splitlines()
    scripts, settings, tabs = [], {}, {}
    primary_nav = False
    current = None
    pending_fold = False
    pending_companion = False
    for number, line in enumerate(lines, 1):
        start = re.search(r'<script\b[^>]*\bid="([\w-]+)"', line)
        if start:
            current = (start[1], number)
        if current and "</script>" in line:
            name, first = current
            block = "\n".join(lines[first - 1:number])
            if assets := web_assets(block):
                block = web_asset(assets[0])
            exports = sorted(set(re.findall(r"window\.(__fw\w+)\s*=(?!=)", block)))
            scripts.append([name, codes(exports) or "—"])
            current = None
        if '<nav class="desktop-nav"' in line:
            primary_nav = True
        if primary_nav:
            for tab in re.findall(r'<button\b[^>]*data-tab="([\w-]+)"', line):
                tabs.setdefault(tab, number)
            if "</nav>" in line:
                primary_nav = False
        if 'class="setting-group is-fold-card"' in line:
            pending_fold = True
        elif 'id="settingsCompanionGroup"' in line:
            pending_companion = True
        if label := setting_label(line):
            settings.setdefault(label, number)
            pending_fold = False
            pending_companion = False
        elif pending_fold and "<summary>" in line:
            if not _fold_has_label(lines, number):
                if m := re.search(r"<summary>(?:<span>)?([^<]+)<", line):
                    if label := _clean_heading(m[1]):
                        settings.setdefault(label, number)
            pending_fold = False
        elif pending_companion and 'class="setting-name"' in line:
            if m := re.search(r'class="setting-name"[^>]*>([^<]+)<', line):
                if label := _clean_heading(m[1]):
                    settings.setdefault(label, number)
            pending_companion = False
        if "<script" in line and "src=" in line:
            for label, _ in asset_settings(line):
                settings.setdefault(label, number)
    sources = [page, *map(web_asset, web_assets(page) + lazy_assets(page) + dynamic_assets(page))]
    contracts = sorted(set(re.findall(r"window\.(__fw\w+)\s*=(?!=)", "\n".join(sources))))
    return tabs, settings, scripts, contracts


def web():
    tabs, settings, scripts, contracts = web_inventory()
    page = read(ROOT / "web/index.html")
    on_demand = (codes(lazy_assets(page)) + ' · each is a `rel="lazy-script"` link that `window.fwLoadScript(id)` runs once.')
    if dyn := dynamic_assets(page):
        on_demand += "\n\nDynamic ES module imports: " + codes(dyn) + "."
    return "\n\n".join([
        "Tab IDs (Settings opens from the header, Orbit from Fleet) · " + codes(tabs),
        "### Dashboard assets in document order",
        codes(web_assets(page)),
        "### Named scripts",
        table(["Script ID", "Direct window assignments"], scripts),
        "### Scripts loaded on demand",
        on_demand,
        "### Settings groups",
        f"**{len(settings)} settings groups** in document order.",
        table(["Label"], [[k] for k in settings]),
        "### Global contracts",
        "Direct assignments across all scripts, including anonymous blocks. Prefix each with `window.`.",
        *[codes(contracts[i:i+8]) for i in range(0, len(contracts), 8)]])


def daemon_stores():
    return atlas_inventory.daemon_stores(CRATES, production)


def render():
    desktop = ROOT / "desktop/src"
    folders = sorted(p.name for p in desktop.iterdir() if p.is_dir() and re.fullmatch(r"[\w-]+", p.name) and p.name != "__pycache__")
    builds = sorted(p.relative_to(ROOT).as_posix() for p in (ROOT / "android").glob("**/build*apk.py")
                    if re.fullmatch(r"android/(?:[\w-]+/)*build\w*apk\.py", p.relative_to(ROOT).as_posix()))
    tauri_total, tauri_parts, panel_route_count = atlas_inventory.tauri_ipc_summary(ROOT, production)
    store_count = len(daemon_stores())
    stores_md = atlas_inventory.storage_table(CRATES, production, table)
    return f"""# Orbis Application Architecture Map

Generated from repository source. Edit `tools/generate_architecture_map.py` and regenerate.
See the [Feature Catalog](FEATURE_CATALOG.md) for capabilities and [Architecture](ARCHITECTURE.md) for design context.

## System Topology Diagram

```mermaid
flowchart TD
    Clients["Web UI / Android / iOS / Expo / Tauri"] --> Proxy["Local / Tailscale reverse proxy"]
    Proxy --> Daemon["fw-daemon · HTTP / IPC"]
    CLI["fleet-watch CLI"] --> Daemon
    MCP["fw-mcp · stdio"] --> Daemon
    Daemon --> Host["Web Host"]
    Daemon --> Router["Prompt Router"]
    Daemon --> Delegates["Delegates"]
    Daemon --> Schedules["Schedules"]
    Daemon --> RAG["RAG Engine"]
    Daemon --> Meters["Meters / Pacing"]
    Daemon --> Bridge["T3 bridge · SQLite reads / CLI delivery"]
    Schedules --> Router
    Delegates --> Router
    RAG --> Router
    Meters --> Router
    Router --> Pacing["Never hold / slow / auto - slow admits one worker on an idle host, auto follows pace and host load"]
    Router --> Providers["External / local providers · Claude / Codex / Gemini (AGY) / Qwen4 / Bonsai / Colab"]
    Bridge --> ClientCLI["T3 Code"]
```

The proxy is optional. Local clients can connect directly. The CLI and MCP server also read local state.

## Rust Workspace Crates & Binaries

Paths are relative to each `rust/crates/<crate>/src/`. Module counts exclude main and lib roots.

{workspace()}

## Daemon HTTP API Surface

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

### Typed v1 payloads

The core request and response types live in `rust/crates/fw-contract/src/`. The OpenAPI 3.1
generator builds component schemas and operation references together with `schemars`.
Regenerate from the repository root in this order.

```sh
cargo run --locked --manifest-path rust/Cargo.toml -p fw-contract --example openapi
python -I -X utf8 tools/generate_v1_clients.py
```

The second command reads `docs/openapi.v1.json` and writes the web route table and both
clients’ `src/generated/v1-client.ts` and `src/generated/v1-contract.ts`. Use `V1Requests` and
`V1Responses` by operation name. Callers still validate incoming data at runtime.

## CLI & MCP Surface

{commands()}

{tools()}

## Web UI Architecture

Search `web/index.html` by script ID or setting label.
Large scripts and styles are bundles under `web/assets/bundles/`. A bundle either holds its code or lists `#part` files.
The daemon joins the parts in list order (`web_host_routes/web_ui/bundles.rs`). Parts are fragments that share one scope, so
they do not run alone. Keep the list and `web_ui/embedded_bundles.rs` in the same order.

{web()}

## Desktop (Tauri) & Android/Mobile Shells

- Desktop starts at `desktop/src/main.tsx` → `App.tsx`. Top-level directories include {codes(folders)}.
- Native entry at `desktop/src-tauri/src/main.rs`. Follow `lib.rs` and `daemon_client.rs` for daemon calls.
- Tauri IPC registers {tauri_total} `#[tauri::command]` handlers across {", ".join(tauri_parts)}, plus `panel_ipc.rs` (`daemon_panel_request`, {panel_route_count} allowlisted `PANEL_ROUTES`).
- Android APK build entrypoints include {codes(builds)}. Each shell has its own AndroidManifest.xml.
- The iOS WebView shell starts at `ios/FleetWatchApp/Sources/FleetWatchApp.swift` and embeds the web UI in WKWebView.
- Expo Mobile starts at `mobile/index.ts` → `mobile/src/App.tsx`. Build profiles live in `mobile/eas.json`.

## RAG & Storage Architecture

Registered daemon stores from `rust/crates/fw-daemon/src/store_registry.rs` ({store_count} active entries).
`state_dir` paths are relative to the daemon state directory; `external` paths use `<parent>`, `<fw>`,
`<skill>`, `<spill-dir>` or `<home>` roots. Unregistered SQLite stores (`index/symbols.sqlite3`,
`index/vectors/*.vectors.sqlite3`, `lessons/lessons.sqlite3`) and legacy JSON seams remain tracked in
`rust/store-policy/legacy.json`.

{stores_md}

1. `rag_indexer/sweep.rs` scans each available repository in its own transaction and registers project collections. `rag_indexer/purge.rs` removes withdrawn data.
   `POST /v1/rag/rebuild` scans sources when symbols are missing or `reindex` is true. Check `GET /v1/rag/sync` for sync progress.
2. `rag_sqlite.rs` reads the SQLite indexes. Keep WAL and shared-memory sidecars with a live database.
3. `rag_vector_provider.rs` handles vector retrieval. A local loopback embedder supplies query vectors for compact int8 shard search.
4. `dynamic_rag.rs` combines ranked candidates with reciprocal rank fusion (RRF) in hybrid mode. `fw-core/src/rag_compact.rs` defines the compact format.
5. The shared packet builder in context_packet.rs reserves mandatory rules first. The daemon reads excluded_paths from rag-policy.json before source access.
6. project_memory/routine.rs saves explicit browser preferences at dispatch. Task completion archives them. The project memory API returns audit rows and accepts restore requests.
7. http/peer_export.rs checks the original task before tailnet serialization. Only sanitized learning deltas up to 4 KiB may accompany a peer receipt.
8. http/peers.rs binds workers to a peer session and rechecks the receiver's project allowlist on handoff.
   workload_balancer/linked.rs filters results and limits each summary and log excerpt to 8 KiB.

Tool receipts use the admitted thread's JSONL log. `harness_api/context/receipts.rs` builds a
request-local FTS5 index from one redacted result. It stays out of the shared RAG indexes.
Native prompts and recorded web prompts both use `assemble_thread_messages`.

## Test Suites & CI Verification Gates

| Scope | Discovery or command |
| --- | --- |
| Rust workspace | `cargo test --manifest-path rust/Cargo.toml --workspace --locked` |
| Web | Files matching `tests/*.test.*` |
| Android web settings | `tests/fw_android/phone_settings.test.js` (discovered separately from Web) |
| Live daemon E2E | `tests/test_live_daemon_regression.py` starts a built `fw-daemon` on a loopback port with a temporary state directory and checks the HTTP and dashboard contract |
| Desktop | Files matching `desktop/src/**/*.test.*` |
| OSS metadata and privacy | Files matching `tests/test_oss_*.py` |
| CORE | `python -I -B -X utf8 tools/verify.py --suite core` on the proposed commit |

See `.github/workflows/ci.yml` for the PR matrix. Focused map checks cover only this reference.

## How Continuous Updates Work

Run from the repository root after changing a mapped surface.

```sh
python -I -B -X utf8 tools/generate_architecture_map.py
python -I -B -X utf8 tools/generate_architecture_map.py --check
```

Commit the refreshed document with the source change. The Python test suite checks drift.
Both check modes compare exact bytes because the map has no timestamp or commit ID.
For a daily scheduler, run the generator with `--out <registered-root>/docs/ARCHITECTURE_MAP.md`
and check that path with `--check --out`. The next enabled RAG sync picks up changed Markdown.
"""


def generate(render, output, title, description):
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--out", type=Path, default=output)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--strict", action="store_true", help="Exact byte check (also the default for --check)")
    args = parser.parse_args()
    data = render().encode("utf-8")
    if args.check or args.strict:
        if not args.out.is_file():
            print(f"{title} missing. Run the generator.", file=sys.stderr)
            return 1
        old = args.out.read_bytes()
        if old != data:
            line = next((n for n, (a, b) in enumerate(zip(old.splitlines(True), data.splitlines(True)), 1)
                         if a != b), min(len(old.splitlines()), len(data.splitlines())) + 1)
            print(f"{title} drift at line {line} ({len(old)} → {len(data)} bytes). Regenerate.", file=sys.stderr)
            return 1
    else:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_bytes(data)
    return 0


def main():
    return generate(render, OUTPUT, "Architecture map", __doc__)


if __name__ == "__main__":
    sys.exit(main())
