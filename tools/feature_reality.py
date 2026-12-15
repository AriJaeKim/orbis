"""Static wiring evidence for the feature catalog. No host state or network access."""
from collections import Counter
import hashlib
import json
import os
import subprocess
from pathlib import Path
import re

from tools import generate_architecture_map as atlas
from tools.settings_bindings import has_binding, script_controls

ROOT, CRATES = atlas.ROOT, atlas.CRATES
DAEMON = CRATES / "fw-daemon/src"
MANIFEST = ROOT / "docs/feature_reality_manifest.json"
LIVE, BUILT, PARTIAL, DEAD = STATUSES = (
    "Live & Wired", "Built / Unwired", "Partially Wired / Drifted", "Dead / Legacy")
ROUTE = r"/(?:api|v1)/[a-z0-9_/-]+"


def code(text):
    # Anchor comment starts so string literals such as image/* cannot swallow scripts.
    return re.sub(r"(?ms)(?<!\S)(?:/\*.*?\*/|//[^\n]*)", "", text)


def rust(path):
    source = atlas.production(path)
    # Some crates put test-only functions or differently named test modules inline.
    source = re.sub(r"(?ms)^#\[cfg\(test\)\]\s*(?:#\[[^\n]+\]\s*)*(?:pub )?(?:fn|mod) \w+[^\n]*?\{.*?^}",
                    "", source)
    return code(source)


def handlers():
    """Require a dispatch arm, not just a path declared in a route module."""
    http = rust(DAEMON / "http.rs")
    dispatch = http.split("fn resource(", 1)[1].split("\n}", 1)[0]
    paths = set(re.findall(f'"({ROUTE})"', dispatch))
    keys = set(re.findall(r"\b[A-Z][A-Z_0-9]+\b", dispatch))
    if "auth::respond(" in http:
        auth = rust(DAEMON / "http/auth.rs")
        for key, alias in re.findall(r"(AUTH_\w+) as (\w+)", auth):
            if re.search(rf"\b{alias} =>", auth):
                keys.add(key)
    for file in DAEMON.glob("*.rs"):
        for key, path in re.findall(r'const (\w+):\s*&str\s*=\s*"(' + ROUTE + ')"', rust(file)):
            if key in keys:
                paths.add(path)
    # User cores dispatch through a suffix parser outside the atlas literal inventory.
    if "cores::suffix(p)" in dispatch:
        paths.update(re.findall(r'strip_prefix\("(' + ROUTE + r')"\)', rust(DAEMON / "cores.rs")))
    return paths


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
    arguments = set(re.findall(CALL + r"&?([\w.]+)", source))
    arguments.update(re.findall(r"\b(?:path|route):\s*(\w+)", source))
    declarations = re.findall(r"\b(?:const|let(?: mut)?)\s+(\w+)(?::\s*&str)?\s*=\s*"
                              r"(?:format!\()?" + LITERAL, source)
    arguments.update(re.findall(r'"(?:GET|POST|PATCH|DELETE|PUT) \{(\w+)\} HTTP/', source))
    paths.update(path for key, path in re.findall(r"(\w+):\s*" + LITERAL, source)
                 if "IE.api." + key in arguments)
    # Rust clients also pass route fields and method/path tuples to their transport.
    if re.search(r"\b(?:loopback_request|loopback_exchange|client\.request|daemon_request)\(", source):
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
    for root in (CRATES / "fw-cli/src", CRATES / "fw-mcp/src", ROOT / "desktop/src-tauri/src"):
        for path in root.rglob("*.rs"):
            if not re.search(r"(^|/)(?:tests?|[^/]+_tests?)(?:/|\.rs$)", path.relative_to(root).as_posix()):
                yield rust(path)


def family_status(routes, registered, called):
    wired = set(routes) & registered & called
    if not wired:
        return BUILT if registered.intersection(routes) else DEAD
    return LIVE if len(wired) == len(routes) else PARTIAL


def mounted(entry):
    """Follow relative runtime imports, checking component use at each JSX edge."""
    entry = entry.resolve()
    pending, seen = [entry], {}
    while pending:
        path = pending.pop()
        if path in seen:
            continue
        source = seen[path] = code(atlas.read(path))
        for match in re.finditer(
                r"""(?:\b(?:import|export)\s+(?!type\b)([^;]+?)\s+from\s+|\bimport\(\s*)"""
                r"""["'](\.[\w./-]+)["']""", source):
            names, relative = match.groups()
            base = (path.parent / relative).resolve()
            target = next((file for file in (base.with_suffix(".tsx"), base.with_suffix(".ts"),
                                             base / "index.ts", base / "index.tsx") if file.is_file()), None)
            if not target or not target.is_relative_to(entry.parent) or "__tests__" in target.parts:
                continue
            if {"test", "spec"} & set(target.stem.split(".")):
                continue
            if target.suffix == ".tsx":
                if match[0].startswith("export"):
                    # An index can re-export unused siblings. Require JSX in an importer.
                    if not any(re.search(rf"<{target.stem}(?=[\s/>])", text) for text in seen.values()):
                        continue
                    pending.append(target)
                    continue
                if names:
                    local = [part.strip().split()[-1] for part in names.strip("{} \n").split(",")
                             if part.strip() and not part.strip().startswith("type ")]
                    haystacks = (source,)
                else:
                    prefix = source[max(0, match.start() - 300):match.start()]
                    lazy = re.search(r"(export\s+const\s+\{[^;]*?)?Panel:\s*(\w+)[^;]*$", prefix)
                    local = [lazy[2] if lazy else target.stem]
                    haystacks = seen.values() if (lazy and lazy[1]) else (source,)
                if not any(re.search(r"<" + re.escape(name) + r"(?=[\s/>])", text)
                           for name in local for text in haystacks):
                    continue
            pending.append(target)
    return seen


def desktop(views, panels, graph):
    app = graph.get((ROOT / "desktop/src/App.tsx").resolve(), "")
    ids = dict(re.findall(r'id:\s*"(\w+)",\s*label:\s*"([\w -]+)"', app))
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
    aliases = {}
    for checks, target in re.findall(r'if \(([^)]+)\) \{\s*targetTab = "(\w+)"', switch):
        aliases.update(dict.fromkeys(re.findall(r'targetTab === "(\w+)"', checks), target))
    return {tab: LIVE if bound and aliases.get(tab, tab) in targets else BUILT for tab in tabs}


def web_scripts(page):
    scripts = re.findall(r"<script\b[^>]*>(.*?)</script>", page, re.S)
    scripts.extend(atlas.read(ROOT / "web" / path) for path in
                   re.findall(r'<script\b[^>]*src="(assets/(?:[\w-]+/)*[\w.-]+\.js)"', page))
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
            wired = has_binding(block, bound, lines[start - 1] if start else "") or any(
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
                selected = any(re.search(rf"(?<!\w){key}\s*=>|\bname == {key}", handler) for key in keys)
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


def hooks():
    folder = CRATES / "fw-hooks/src"
    modes = rust(folder / "main.rs").split("match module.as_str() {", 1)[1].split("_ =>", 1)[0]
    guards = dict(re.findall(r'const (\w+): &str = "(\w+)"', rust(folder / "guards.rs")))
    names = re.findall(r'"(\w+)" =>', modes)
    names.extend(value for key, value in guards.items() if re.search(rf"\b{key}\b", modes))
    for module in re.findall(r"(\w+)::MODULE_NAME\s*(?:\||=>)", modes):
        names.append(re.search(r'const MODULE_NAME: &str = "(\w+)"', rust(folder / f"{module}.rs"))[1])
    # The shim offers these modes. Registration belongs to an external host.
    return dict.fromkeys(names, BUILT)


def loops():
    source = rust(DAEMON / "modular_choices.rs")
    constants = dict(re.findall(r'const (\w+): &str = "([\w-]+)"', source))
    for module in re.findall(r"use crate::(\w+)::", source):
        path = DAEMON / f"{module}.rs"
        if path.is_file():
            constants.update(re.findall(r'const (\w+): &str = "([\w-]+)"', rust(path)))
    catalog = source.split("const LOOP_CATALOG:", 1)[1].split("];", 1)[0]
    enrolled = "!entry.opted_in" in rust(DAEMON / "schedules/service.rs")
    result = {}
    for spec in catalog.split("LoopCatalogSpec {")[1:]:
        key = re.search(r'id: ("?[\w-]+"?),', spec)[1]
        name = key.strip('"') if key.startswith('"') else constants[key]
        enabled = "default_enabled: true" in spec
        result[name] = (PARTIAL if enrolled else LIVE) if enabled else BUILT
    return result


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
    entry = ROOT / "mobile/src/App.tsx"
    app = code(atlas.read(entry))
    for screen in re.findall(r"""from ['"]\./screens/(\w+)['"]""", app):
        file = entry.parent / "screens" / (screen + ".tsx")
        result[screen] = LIVE if file.is_file() and re.search(rf"<{screen}\b", app) else BUILT
    return result


def apply_gaps(matrix, gaps, registered, bindings=()):
    changes, evidence, sources = {}, {}, {}
    for gap in gaps:
        surface, status, names = gap["surface"], gap["status"], gap["items"]
        note, path = gap["note"], gap["source"]
        if (status not in (BUILT, PARTIAL, DEAD) or not names or not note.strip()
                or any(char in note for char in "|\n\r[]<>`") or Path(path).is_absolute() or ".." in Path(path).parts
                or not re.fullmatch(r"[\w./-]+", path) or not (ROOT / path).is_file()
                or not (ROOT / path).resolve().is_relative_to(ROOT)
                or ("route" in gap and gap["route"] not in registered)):
            raise ValueError(f"Invalid reality gap: {gap}")
        if path not in sources:
            sources[path] = atlas.read(ROOT / path)
        token = gap.get("source_token", gap.get("route"))
        if not isinstance(token, str) or not token.strip() or token not in sources[path]:
            raise ValueError(f"Missing or stale reality evidence in {path}: {token!r}")
        for name in names:
            if name not in matrix.get(surface, {}) or (surface, name) in changes:
                raise ValueError(f"Stale or duplicate reality override: {surface} / {name}")
            # Losing a mount or handler must remain visible even for a known gap.
            current = matrix[surface][name]
            if current == status:
                raise ValueError(f"No-effect reality override: {surface} / {name}")
            untracked_setting = surface == "Settings groups" and name not in bindings
            applies = status == DEAD or current == LIVE or (untracked_setting and current == BUILT)
            changes[surface, name] = status if applies else current
        evidence.setdefault((surface, status, path, note), []).extend(names)
    for (surface, name), status in changes.items():
        matrix[surface][name] = status
    rows = []
    for (surface, _, path, note), names in evidence.items():
        affected = atlas.codes(n.lstrip("/") for n in names) if len(names) <= 6 else f"{len(names)} entries"
        rows.append([surface, affected, f"[{Path(path).name}](../{path}) · {note}"])
    return rows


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
    web = web_calls(page, scripts)
    called = web.copy()
    for source in graph.values():
        called.update(requests(source))
    for source in native_callers():
        called.update(requests(source))
    matrix = {
        "API route families": {key: family_status(paths, registered, called) for key, paths in families.items()},
        "MCP tools": mcp(modules),
        "CLI commands": cli(commands),
        "Web tabs": web_tabs(tabs, script, page),
        "Settings groups": settings_status(settings, page, scripts, registered & web, manifest["bindings"]),
        **desktop(views, panels, graph),
        "Hook modes": hooks(),
        "Curated loops": loops(),
        "Mobile shells and screens": mobile(),
    }
    mounted_count = sum(s == LIVE for s in matrix["Desktop panels"].values())
    routes = {route for paths in families.values() for route in paths}
    signals = (f"Found client requests for **{len(routes & registered & called)} of {len(routes)}** "
               f"cataloged routes and reachable mounts for **{mounted_count} of {len(panels)}** desktop panels "
               "before applying behavioral overrides.")
    raw = {surface: items.copy() for surface, items in matrix.items()}
    rows = apply_gaps(matrix, manifest["gaps"], registered, manifest["bindings"])
    changed = sum(status != raw[surface][name] for surface, items in matrix.items()
                  for name, status in items.items())
    total = sum(map(len, matrix.values()))
    signals += (f" Static checks determine **{total - changed}** entries. "
                f"Manifest overrides determine **{changed}** entries.")
    return matrix, rows, signals


DEBT_BASELINE = ROOT / "docs/feature_wiring_debt.json"


def wiring_debt(matrix):
    """Each sorted list is the exact allowance. Its length is the count ceiling."""
    debt = {}
    for surface, items in matrix.items():
        groups = {status: [] for status in STATUSES if status != LIVE}
        for name, status in sorted(items.items()):
            if status == LIVE:
                continue
            if status not in groups:
                raise ValueError(f"Unknown wiring status for {surface} / {name}: {status}")
            groups[status].append(name)
        debt[surface] = groups
    return debt


def check_base_debt(baseline):
    """Use the PR base commit in CI and the local fork point otherwise."""
    base = os.environ.get("WIRING_BASE_SHA")
    branch = os.environ.get("GITHUB_BASE_REF") or "dev"

    def git(*args):
        return subprocess.check_output(["git", *args], cwd=ROOT, encoding="utf-8").strip()

    if not base:
        ref = f"refs/remotes/origin/{branch}"
        if not os.environ.get("GITHUB_BASE_REF") and (
            not (ROOT / ".git").exists() or
            subprocess.run(["git", "show-ref", "--verify", "--quiet", ref], cwd=ROOT).returncode == 1
        ):
            return
        base = git("merge-base", "HEAD", ref)

    path = DEBT_BASELINE.relative_to(ROOT).as_posix()
    if not git("ls-tree", base, "--", path):
        # First rollout only. Pin the inventory generated from dev at 893caf16.
        digest = hashlib.sha256(json.dumps(baseline, sort_keys=True).encode()).hexdigest()
        if digest != "c7448c5441f591fed4f0725f4288e3f2a25816ddc39508ff59dcd4ee7360080e":
            raise ValueError("Missing base wiring debt file and unexpected initial inventory")
        return
    previous = json.loads(git("show", f"{base}:{path}"))
    check_shrink_only(baseline, previous)


def check_shrink_only(baseline, previous):
    for surface, groups in baseline.items():
        for status, names in groups.items():
            added = set(names) - set(previous.get(surface, {}).get(status, []))
            if added:
                raise ValueError(f"Remove additions to docs/feature_wiring_debt.json: "
                                 f"{surface} / {status} / {sorted(added)}")


def check_wiring(matrix, baseline):
    """Require the exact current inventory, including removals."""
    errors = []
    current = wiring_debt(matrix)
    for surface, groups in current.items():
        for status, names in groups.items():
            allowed = baseline.get(surface, {}).get(status, [])
            if not isinstance(allowed, list) or not all(isinstance(n, str) for n in allowed):
                raise ValueError(f"Invalid wiring baseline for {surface} / {status}")
            for name in sorted(set(names) - set(allowed)):
                errors.append(f"{surface} / {name} ({status})")
    if errors:
        raise ValueError("New wiring debt. Wire these entries end to end or remove them:\n"
                         + "\n".join(errors))
    if current != baseline:
        cleared = [f"{surface} / {name} ({status})"
                   for surface, groups in baseline.items()
                   for status, names in groups.items()
                   for name in sorted(set(names) - set(current.get(surface, {}).get(status, [])))]
        raise ValueError("Remove cleared entries from docs/feature_wiring_debt.json "
                         "and keep lists sorted and unique:\n" + "\n".join(cleared))


def scorecard(matrix, gaps, signals):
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
    return "\n\n".join([
        "## Feature Reality Scorecard & Open Gaps",
        "These counts describe source wiring. Deployment and runtime behavior require separate checks. "
        "Each surface counts once per inventory. "
        "API families need dispatch and a client request for every literal or prefix. Mixed coverage is partial. "
        "A settings group needs a bound control, which can act locally. Dynamic calls can be missed. "
        "Built includes external hooks and opt-in features. "
        "Legacy includes duplicate controls and aliases that may still serve callers.",
        signals,
        atlas.table(["Surface", *STATUSES, "Total"], counts),
        "<details><summary>Per-surface status matrix (API families omit the leading slash)</summary>",
        atlas.table(["Surface", "Status", "Entries"], groups),
        "</details>",
        "### Open gaps",
        "The [classifier](../tools/feature_reality.py) checks client requests, command and tool dispatch, "
        "control bindings, app mounts and loop defaults. Review the [manifest](feature_reality_manifest.json) "
        "when controls change or a behavioral gap closes. Each override requires a registered route or "
        "an exact source excerpt. Remove the override after verifying the fix.",
        atlas.table(["Surface", "Affected entries", "Evidence and follow-up"], gaps),
    ])
