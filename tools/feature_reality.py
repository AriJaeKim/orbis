"""Static wiring evidence for the feature catalog. No host state or network access."""
from collections import Counter
from functools import cache
import json
from pathlib import Path
import re

from tools import catalog_wiring, feature_reality_callers, generate_architecture_map as atlas
from tools import internal_module_callers, probe_callers
from tools.feature_reality_manifest import apply_advisories, apply_gaps
from tools.daemon_routes import ROUTE, code, resource_aliases, rust, uncalled_resource_aliases
from tools.tauri_calls import invocations
from tools.settings_bindings import has_binding, script_controls
from tools.wiring_ratchet import DEBT_BASELINE, check_base_debt, check_shrink_only, check_wiring, wiring_debt
INTERNAL_DEBT_BASELINE = internal_module_callers.DEBT_BASELINE
internal_modules = internal_module_callers.classify
check_internal_wiring = internal_module_callers.check_internal_wiring
check_internal_base_debt = internal_module_callers.check_base_debt

ROOT, CRATES = atlas.ROOT, atlas.CRATES
DAEMON = CRATES / "fw-daemon/src"
MANIFEST = ROOT / "docs/feature_reality_manifest.json"
LIVE, BUILT, PARTIAL, DEAD = STATUSES = (
    "Live & Wired", "Built / Unwired", "Partially Wired / Drifted", "Dead / Legacy")
HOOK_SURFACE = "Hook modes"
LOOP_SURFACE = "Curated loops"


def routing_source():
    return atlas.routing_source(lambda name: rust(DAEMON / f"{name}.rs"))


def handlers():
    """Use the same mounted path templates as the architecture map."""
    return {path for _, path in atlas.route_operations()}


def request_keys(paths):
    """Callers prove a dynamic prefix, not every possible action or method."""
    return {path.partition("{")[0] for path in paths}


# Match a request argument, including query strings, format! and dynamic item prefixes.
# Exclude strings in help text, labels and declarations without a matching use.
CALL = (r"\b(?:fetch|apiJson(?:Live)?|safeFetchJson|fetchWorkspaceJson|fetchChatList|readJson|"
        r"request(?:Rag)?|postJson|loopback_(?:request|post))\s*\(\s*(?:&?endpoint,\s*)?"
        r'(?:"(?:GET|POST|PATCH|DELETE|PUT)",\s*)?(?:&?format!\(\s*)?')
LITERAL = r"""["'`](?:\$\{\w+\})?(""" + ROUTE + r""")(?=["'`?{$])"""


def requests(source):
    if "/v1/" not in source and "/api/" not in source:
        return set()
    paths = set(re.findall(CALL + LITERAL, source))
    paths.update(feature_reality_callers.deadline_callers(source))
    arguments = set(re.findall(CALL + r"&?([\w.]+)", source))
    arguments.update(re.findall(r"\b(?:path|route):\s*(\w+)", source))
    declarations = re.findall(r"\b(?:const|let(?: mut)?)\s+(\w+)(?::\s*&str)?\s*=\s*"
                              r"(?:format!\()?" + LITERAL, source)
    arguments.update(re.findall(r'"(?:GET|POST|PATCH|DELETE|PUT) \{(\w+)\} HTTP/', source))
    paths.update(path for key, path in re.findall(r"(\w+):\s*" + LITERAL, source)
                 if "IE.api." + key in arguments or "CFG.api." + key in arguments)
    # Rust clients also pass route fields and method/path tuples to their transport.
    if re.search(r"\b(?:loopback_request|loopback_exchange|exchange_json|client\.request|daemon_request|exchange)\(", source):
        paths.update(re.findall(r'\broute:\s*(?:format!\()?' + LITERAL, source))
        paths.update(re.findall(r'\("(?:GET|POST|PATCH|DELETE|PUT)",\s*' + LITERAL, source))
        arguments.update(re.findall(r'"(?:GET|POST|PATCH|DELETE|PUT)",\s*(\w+)', source))
        constants = dict(declarations)
        for var, key in re.findall(r'let (\w+) = format!\("\{(\w+)\}/', source):
            if var in arguments and key in constants:
                paths.add(constants[key] + "/")
    paths.update(path for name, path in declarations if name in arguments)
    # Optional item ID concatenated to the collection URL.
    for base in re.findall(LITERAL + r'"\s*\+\s*\(\w+\s*\?\s*"/"\s*\+', source):
        if base in paths:
            paths.add(base + "/")
    return paths


def web_requests(script):
    paths = requests(script)
    # Trace actual request arguments through the web client's generated route map.
    # Neither importing the module nor mentioning a route in a label is a call.
    if re.search(r'const\s*{\s*V1_ROUTES\s*}\s*=\s*await import\("\./assets/generated/v1-routes\.js"\)', script):
        exports = atlas.read(ROOT / "web/assets/generated/v1-routes.js")
        routes = dict(re.findall(r'^  (\w+): "(' + ROUTE + ')",$', exports, re.M))
        for key in re.findall(CALL + r"V1_ROUTES\.(\w+)(?=\s*[,)+])", script):
            if key in routes:
                paths.add(routes[key])
        # Substituting an encoded ID proves use of the item prefix, not a static route.
        items = dict(re.findall(r'^  (\w+): "(' + ROUTE + r')\{id\}(?:/[a-z0-9_-]+)?",$', exports, re.M))
        replace_id = r'V1_ROUTES\.(\w+)\.replace\("\{id\}",\s*encodeURIComponent\([\w.]+\)\)(?=\s*[,)])'
        for key in re.findall(CALL + replace_id, script):
            if key in items:
                paths.add(items[key])
    # Resolve the page's local request helpers within their own script. A
    # suffix argument is evidence only when the helper passes it to fetch.
    for match in re.finditer(r"function request\(([^)]*)\)\s*\{", script):
        args = match[1].split(",")
        body = script[match.end():match.end() + 600]
        fetch = re.search(r'fetch\("(' + ROUTE + r')"\s*\+\s*(\w+)', body)
        if not fetch:
            continue
        base, suffix = fetch.groups()
        if args[0].strip() == suffix:
            paths.update(base + item for item in re.findall(r'\brequest\("([\w-]+)"', script))
        elif len(args) > 1 and args[1].split("=")[0].strip() == suffix:
            if re.search(r'\brequest\([^,\n]+,\s*(?:[^,\n]*\?\s*)?"/"\s*\+', script):
                paths.add(base + "/")
    return paths


def native_callers():
    for root in (CRATES / "fw-cli/src", CRATES / "fw-mcp/src", CRATES / "fw-hooks/src",
                 ROOT / "desktop/src-tauri/src"):
        for path in root.rglob("*.rs"):
            if not re.search(r"(^|/)(?:tests?|[^/]+_tests?)(?:/|\.rs$)", path.relative_to(root).as_posix()):
                yield rust(path)


def tool_probe_callers(probe=ROOT / "tools/doctor_probe.py"):
    """Detect verified HTTP probes from tools/doctor_probe.py via AST analysis."""
    if not probe.is_file():
        return set()
    return probe_callers.python_probe_callers(atlas.read(probe))


def migrated_aliases(registry, registered, called):
    """Only retire unused compatibility paths with a verified live replacement."""
    return {
        row["path"]: row["alias_of"] for row in registry["routes"]
        if row.get("successor_live", True) and row["path"] in registered
        and row["path"] not in called and row["alias_of"] in registered and row["alias_of"] in called
    }


def family_status(routes, registered, called):
    wired = set(routes) & registered & called
    if not wired:
        return BUILT if registered.intersection(routes) else DEAD
    return LIVE if len(wired) == len(routes) else PARTIAL


def jsx_uses(name, source):
    """Follow a memo wrapper only when the wrapper itself appears in JSX."""
    if re.search(rf"<{re.escape(name)}(?=[\s/>])", source):
        return True
    wrapper = rf"\bconst\s+(\w+)\s*=\s*memo\(\s*{re.escape(name)}\s*\)"
    return "memo(" in source and any(re.search(rf"<{alias}(?=[\s/>])", source) for alias in re.findall(wrapper, source))


def mounted(entry):
    """Follow relative runtime imports, checking component use at each JSX edge."""
    entry, pending, seen, deferred = entry.resolve(), [entry.resolve()], {}, []
    while pending or deferred:
        if not pending:
            ready = [t for t, ns in deferred if t not in seen and any(
                jsx_uses(n, s) for n in ns for s in seen.values())]
            if not ready:
                break
            pending.extend(ready)
            deferred = [(t, ns) for t, ns in deferred if t not in ready]
            continue
        path = pending.pop()
        if path in seen:
            continue
        source = seen[path] = code(atlas.read(path))
        for match in re.finditer(
                r"""(?:\b(?:import|export)\s+(?!type\b)([^;]+?)\s+from\s+|\bimport\(\s*)"""
                r"""["'](\.[\w./-]+)["']""", source):
            names, relative = match.groups()
            base = (path.parent / relative).resolve()
            exts = (".tsx", ".ts", ".jsx", ".js")
            stem = base.with_suffix("") if base.suffix in exts else base
            target = next((f for p in (stem, base / "index") for e in exts if (f := Path(f"{p}{e}")).is_file()), None)
            if not target or not target.is_relative_to(entry.parent) or "__tests__" in target.parts or ({"test", "spec"} & set(target.stem.split("."))):
                continue
            if target.suffix in (".tsx", ".jsx"):
                if match[0].startswith("export"):
                    if not any(re.search(rf"<{target.stem}(?=[\s/>])", text) for text in seen.values()):
                        deferred.append((target, [target.stem]))
                        continue
                    pending.append(target)
                    continue
                if names:
                    local, haystacks = [p.strip().split()[-1] for p in names.strip("{} \n").split(",") if p.strip() and not p.strip().startswith("type ")], (source,)
                else:
                    prefix = source[max(0, match.start() - 300):match.start()]
                    lazy = re.search(r"(export\s+const\s+\{[^;]*?)?Panel:\s*(\w+)[^;]*$", prefix)
                    if (not lazy and "WORKBENCH_PANELS" in source
                            and re.search(r'\bdef\(\s*"[\w-]+",[^;]*\(\)\s*=>\s*$', prefix)
                            and "const Selected = panel.Component" in source and "<Selected" in source):
                        pending.append(target)
                        continue
                    local, haystacks = [lazy[2] if lazy else target.stem], (seen.values() if (lazy and lazy[1]) else (source,))
                if not any(jsx_uses(n, t) for n in local for t in haystacks):
                    if not names and lazy and lazy[1]:
                        deferred.append((target, local))
                    continue
            pending.append(target)
    return seen


def tauri_commands(directory, graph):
    defined, registered = set(), set()
    for path in directory.rglob("*.rs"):
        source = rust(path)
        defined.update(re.findall(
            r"#\[tauri::command(?:\([^]]*\))?\]\s*(?:#\[[^]]+\]\s*)*"
            r"(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(\w+)", source))
        for block in re.findall(r"\bgenerate_handler!\s*\[([^]]*)\]", source):
            registered.update(re.findall(r"(\w+)\s*(?=,|$)", block))
    called = set().union(*(invocations(source) for source in graph.values()))
    # A definition keeps its inventory slot even if a caller lacks registration.
    return {name: PARTIAL if name not in defined else
            LIVE if name in registered and name in called else BUILT
            for name in sorted(defined | called)}


def desktop_view_ids(registry):
    """Keep catalog identities stable when destination labels change."""
    block = registry.partition("export const LEGACY_VIEWS = [")[2].partition("] as const")[0]
    return dict(re.findall(r'id:\s*"(\w+)"[^{}]*catalog:\s*"([\w -]+)"', block))


def desktop(views, panels, graph):
    app = graph.get((ROOT / "desktop/src/App.tsx").resolve(), "")
    ids = desktop_view_ids(graph.get((ROOT / "desktop/src/routeRegistry.tsx").resolve(), ""))
    active = {ids[key] for key in re.findall(r'view === "(\w+)" &&', app) if key in ids}
    mounted_names = {p.stem for p in graph if p.suffix == ".tsx"}
    return {
        "Desktop views": {name: LIVE if name in active else BUILT for name in views},
        "Desktop panels": {name: LIVE if name in mounted_names else BUILT for name in panels},
    }


def web_tabs(tabs, script, page):
    switch = script.partition("function switchTab(")[2].partition("\n  }")[0]
    targets = set(re.findall(r'id="tab-([\w-]+)"', page))
    bound = 'switchTab(btn.getAttribute("data-tab"))' in script and '"tab-" + targetTab' in switch
    routes = switch.partition("const routes = {")[2].partition("};")[0]
    aliases = dict(re.findall(r'(\w+):\s*"(\w+)"', routes)) if "routes[tabName]" in switch else {}
    for checks, target in re.findall(r'if \(([^)]+)\) \{\s*targetTab = "(\w+)"', switch):
        aliases.update(dict.fromkeys(re.findall(r'targetTab === "(\w+)"', checks), target))
    return {tab: LIVE if bound and aliases.get(tab, tab) in targets else BUILT for tab in tabs}


def web_scripts(page):
    scripts = re.findall(r"<script\b[^>]*>(.*?)</script>", page, re.S)
    for path in atlas.web_assets(page) + atlas.lazy_assets(page) + atlas.dynamic_assets(page):
        source = atlas.web_asset(path).replace('import("/assets/', 'import("./assets/')
        # Resolve the generated module relative to the script that imports it.
        if Path(path).parent == Path("assets"):
            source = source.replace('import("./generated/v1-routes.js")', 'import("./assets/generated/v1-routes.js")')
        scripts.append(source)
    return [code(block) for block in scripts]


def web_calls(page, scripts):
    web = set().union(*(web_requests(block) for block in scripts))
    for _, action in re.findall(r"""on(?:click|change|input)=(["'])(.*?)\1""", page):
        web.update(requests(action))
    return web


def settings_status(settings, page, script, endpoints, bindings):
    """Prefer explicit route checks for curated controls. Otherwise look for events."""
    scripts = [code(script)] if isinstance(script, str) else script
    bound = set().union(*(script_controls(block) for block in scripts))
    lines = page.splitlines()
    result = {}
    if bindings.keys() - settings.keys():
        raise ValueError("Stale settings binding")
    starts = sorted(settings.values())
    for i, label in enumerate(sorted(settings, key=settings.get)):
        start = starts[i] - 1
        end = starts[i + 1] - 1 if i + 1 < len(starts) else len(lines)
        previous = lines[start - 1] if start else ""
        generated = dict(atlas.asset_settings(lines[start])).get(label)
        if generated:
            previous, block = generated
        else:
            block = re.split(r"</?script\b", "\n".join(lines[start:end]), maxsplit=1)[0]
        block = re.sub(r"<!--.*?-->", "", block, flags=re.S)
        if label in bindings:
            control, event, route = bindings[label]
            wired = control in block and any(event in s for s in scripts) and route in endpoints
        else:
            # Stop at the end of generated markup or a new group/dialog without a catalog label.
            boundary = (r"""['"];\s*\n|<dialog\b|\n\s*<div\b[^>]*\sclass=["']"""
                        r"""(?:setting-group|sheet-backdrop)(?:\s|["'])""")
            block = re.split(boundary, block, maxsplit=1)[0]
            actions = re.findall(r"""on(?:click|change|input)=(["'])(.*?)\1""", block)
            wired = has_binding(block, bound, previous) or any(
                requests(action) & endpoints for _, action in actions)
        result[label] = LIVE if wired else BUILT
    return result


def mcp(modules):
    folder = CRATES / "fw-mcp/src"
    protocol = rust(folder / "protocol.rs")
    registry = rust(folder / "tools/mod.rs")
    connected = all(f"{name}_with_context(" in protocol for name in ("list_tools", "call_tool"))
    result = {}
    for file, names in modules.items():
        module = Path(file).stem
        source = rust(folder / "tools" / file)
        listed = re.search(rf"\b{module}::(?:descriptors?|tool)\(", registry)
        dispatched = f"{module}::handle_call(" in registry and "fn handle_call(" in source
        constants = re.findall(r'const (\w+): &str = "(\w+)"', source)
        # Some clients parse names into requests before entering the shared handler.
        handler = re.split(r"\bfn (?:handle_call|parse_request|build_request)\(", source, maxsplit=1)[-1]
        for name in names:
            if len(names) == 1:
                selected = re.search(rf'"{name}"[^=]*=>\s*\{{?\s*{module}::', registry)
            else:
                keys = [f'"{name}"', *(k for k, v in constants if v == name)]
                selected = any(re.search(rf'(?<!\w){key}(?:\s*\|\s*(?:\w+|"\w+"))*\s*=>|\bname == {key}', handler) for key in keys)
                # Worktree removal is the validated third branch after list and create.
                if name == "worktree_remove":
                    selected = 'client.request("DELETE", &format!("/v1/worktrees/' in handler
            result[name] = LIVE if connected and listed and dispatched and selected else BUILT
    return result


def cli(commands):
    folder = CRATES / "fw-cli/src"
    source = rust(folder / "lib.rs")
    main = rust(folder / "main.rs")
    connected = "fw_cli::run_os_args_streaming(" in main and "run_args(&args)" in source
    result = {}
    for name in commands:
        arm = re.search(rf'"{name}" =>\s*(?:\{{[^}}]*?)?(?:(\w+)::)?(run\w*)\(', source)
        handler = rust(folder / f"{arm[1]}.rs") if arm and arm[1] else source
        result[name] = LIVE if connected and arm and f"fn {arm[2]}(" in handler else BUILT
    return result


def _proof(surface, page, scripts, rows, read):
    if scripts is None:
        page = atlas.read(ROOT / "web/index.html")
        scripts = web_scripts(page)

    @cache
    def daemon(module):
        return read(DAEMON / f"{module}.rs")

    if surface == HOOK_SURFACE:
        @cache
        def hook(module):
            path = CRATES / f"fw-hooks/src/{module}.rs"
            return read(path) if path.is_file() else ""

        installer = read(CRATES / "fw-cli/src/hooks.rs")
        gaps, drift = catalog_wiring.hooks(hook, installer, daemon, page, scripts, cli(["hooks"])["hooks"] == LIVE)
    else:
        gaps, drift = catalog_wiring.loops(daemon, page, scripts)
    grouped = {}
    for name, reasons in gaps.items():
        if reasons:
            grouped.setdefault(tuple(reasons), []).append(name)
    for reasons, names in grouped.items():
        rows.append([surface, atlas.codes(sorted(names)), "Missing or inconsistent evidence for " + ", ".join(reasons) + "."])
    return {name: PARTIAL if name in drift else BUILT if reasons else LIVE for name, reasons in gaps.items()}


def hooks():
    return _proof(HOOK_SURFACE, None, None, [], rust)


def loops():
    return _proof(LOOP_SURFACE, None, None, [], rust)


def mobile():
    result = {}
    for build in (ROOT / "android").glob("**/build*apk.py"):
        manifest = build.with_name("AndroidManifest.xml")
        if manifest.is_file():
            xml = atlas.read(manifest)
            package = re.search(r'package="([\w.]+)"', xml)[1]
            entry = build.parent / "src" / package.replace(".", "/") / "MainActivity.java"
            launches = 'android.intent.action.MAIN' in xml and '".MainActivity"' in xml
            result[package] = LIVE if launches and entry.is_file() else BUILT
    ios = ROOT / "ios/FleetWatchApp/Sources"
    if (ios / "FleetWatchApp.swift").is_file():
        mounted = all((ios / file).is_file() and token in code(atlas.read(ios / file)) for file, token in (
            ("FleetWatchApp.swift", "ContentView()"), ("ContentView.swift", "WebView(controller:"),
            ("WebView.swift", "WKWebView(")))
        result["iOS WebView shell"] = LIVE if mounted else BUILT
    entry = ROOT / "mobile/src/App.tsx"
    app = code(atlas.read(entry))
    for screen in re.findall(r"""from ['"]\./screens/(\w+)['"]""", app):
        file = entry.parent / "screens" / (screen + ".tsx")
        result[screen] = LIVE if file.is_file() and re.search(rf"<{screen}\b", app) else BUILT
    return result


def classify(families, modules, commands, tabs, settings, views, panels):
    manifest = json.loads(atlas.read(MANIFEST))
    page = atlas.read(ROOT / "web/index.html")
    scripts = web_scripts(page)
    script = "\n".join(scripts)
    graph = mounted(ROOT / "desktop/src/main.tsx")
    registered = handlers()
    for label, (_, _, route) in manifest["bindings"].items():
        if route not in registered:
            raise ValueError(f"Unregistered settings route for {label}: {route}")
    web = web_calls(page, scripts) | feature_reality_callers.web_callers(page, scripts)
    called = web.copy()
    called.update(feature_reality_callers.desktop_callers(graph))
    for source in graph.values():
        called.update(requests(source))
    for source in native_callers():
        called.update(requests(source))
    called.update(tool_probe_callers())
    called.update(feature_reality_callers.peer_callers(
        rust(DAEMON / "http/peers.rs"), rust(DAEMON / "tailnet_dispatch.rs")))
    client_routes = {key: request_keys(paths) for key, paths in families.items()}
    registered_keys = request_keys(registered)
    alias_pairs = uncalled_resource_aliases(
        resource_aliases(DAEMON, routing_source()), registered_keys, called)
    migrated = migrated_aliases(json.loads(atlas.read(ROOT / "docs/api_sunset.json")), registered_keys, called)
    # Score a compatibility family through its successors only after every caller has migrated.
    retired = sorted(key for key, paths in client_routes.items() if paths and paths <= migrated.keys())
    for key in retired:
        client_routes[key] = {migrated[path] for path in client_routes[key]}
    proof_rows = []
    matrix = {
        "API route families": {key: family_status(paths, registered_keys, called) for key, paths in client_routes.items()},
        "MCP tools": mcp(modules),
        "CLI commands": cli(commands),
        "Web tabs": web_tabs(tabs, script, page),
        "Settings groups": settings_status(settings, page, scripts, registered & web, manifest["bindings"]),
        "Tauri commands": tauri_commands(ROOT / "desktop/src-tauri/src", graph),
        **desktop(views, panels, graph),
        HOOK_SURFACE: _proof(HOOK_SURFACE, page, scripts, proof_rows, rust),
        LOOP_SURFACE: _proof(LOOP_SURFACE, page, scripts, proof_rows, rust),
        "Mobile shells and screens": mobile(),
    }
    mounted_count = sum(s == LIVE for s in matrix["Desktop panels"].values())
    routes = request_keys(path for paths in families.values() for path in paths)
    signals = (f"Found client requests for **{len(routes & registered_keys & called)} of {len(routes)}** "
               "distinct literals or dynamic prefixes across the full API. "
               f"**{mounted_count} of {len(panels)}** desktop panels have reachable mounts before behavioral overrides.")
    if alias_pairs:
        disclosed = ", ".join(f"{alias} → {target}" for alias, target in alias_pairs)
        signals += f" Uncalled same-`Resource` compatibility aliases (excluded from caller counts): {disclosed}."
    if retired:
        signals += " The scorecard uses registered, called successors for " + ", ".join(retired) + ". The legacy URLs have no callers."
    raw = {surface: items.copy() for surface, items in matrix.items()}
    rows = apply_gaps(matrix, manifest["gaps"], registered, manifest["bindings"])
    advisories = apply_advisories(matrix, manifest.get("advisories", ()), registered)
    changed = sum(status != raw[surface][name] for surface, items in matrix.items()
                  for name, status in items.items())
    total = sum(map(len, matrix.values()))
    signals += (f" Static checks determine **{total - changed}** entries. "
                f"Manifest overrides determine **{changed}** entries.")
    return matrix, rows + proof_rows, signals, advisories


def scorecard(matrix, gaps, signals, advisories=()):
    totals = Counter()
    counts, groups = [], []
    for surface, items in matrix.items():
        tally = Counter(items.values())
        totals.update(tally)
        counts.append([surface, *(str(tally[s]) for s in STATUSES), str(len(items))])
        for status in STATUSES:
            names = sorted(k.lstrip("/") for k, value in items.items() if value == status)
            if names:
                groups.append([surface, status, atlas.codes(names)])
    counts.append(["**Total**", *(str(totals[s]) for s in STATUSES), str(sum(totals.values()))])
    sections = [
        "## Feature Reality Scorecard & Open Gaps",
        "These counts describe source wiring. Deployment and runtime behavior require separate checks. "
        "Each surface counts once per inventory. Tauri commands need registration and a reachable "
        "literal call (including known bridges). Caller-only names indicate drift. "
        "API families need dispatch and a client request for each client-facing literal or prefix. A prefix match does not establish use of each action or HTTP method. Mixed coverage is partial. "
        "A settings group needs a bound control, which can act locally. Dynamic calls can be missed. "
        "Hook modes need shim dispatch, compatible CLI events, matching config consumption, "
        "an authenticated handler, a mounted editor and custom creation. Curated loops need a resolved "
        "Rust prompt, persisted opt-in, authenticated editing and custom creation, and a scheduler "
        "that collects due work and executes prompts. Record-only dispatch cannot qualify. "
        "Legacy includes duplicate controls and aliases that may still serve callers.",
        signals,
        atlas.table(["Surface", *STATUSES, "Total"], counts),
        "<details><summary>Per-surface status matrix (API families omit the leading slash)</summary>",
        atlas.table(["Surface", "Status", "Entries"], groups),
        "</details>",
        "### Open gaps",
        "The [classifier](../tools/feature_reality.py) checks client requests, command and tool dispatch, "
        "control bindings and app mounts. [Hook and loop checks](../tools/catalog_wiring.py) report "
        "missing links per item. Review the [manifest](feature_reality_manifest.json) "
        "when controls change or a behavioral gap closes. Each override requires a registered route or "
        "an exact source excerpt. Remove the override after verifying the fix.",
        atlas.table(["Surface", "Affected entries", "Evidence and follow-up"], gaps),
    ]
    if advisories:
        sections.extend([
            "### Known scope limits & local-only controls",
            "Source-verified behavioral notes tracked in [feature_reality_manifest.json](feature_reality_manifest.json) "
            "for controls whose UI is mounted/bound locally while full daemon wiring or cleanup remains follow-up work.",
            atlas.table(["Surface", "Affected entries", "Audit classification", "Evidence and scope limit"], advisories),
        ])
    return "\n\n".join(sections)
