"""Additional static inventory extractors shared by the architecture map and feature catalog."""
import re


def desktop_view_ids(registry):
    """Keep catalog identities stable when destination labels change."""
    block = registry.partition("export const LEGACY_VIEWS = [")[2].partition("] as const")[0]
    return dict(re.findall(r'id:\s*"(\w+)"[^{}]*catalog:\s*"([\w -]+)"', block))


def primary_tabs(lines):
    """Count the main navigation once. Nested shortcuts also use data-tab."""
    tabs = {}
    primary = False
    for number, line in enumerate(lines, 1):
        if '<nav class="desktop-nav"' in line:
            primary = True
        if primary:
            for tab in re.findall(r'<button\b[^>]*data-tab="([\w-]+)"', line):
                tabs.setdefault(tab, number)
            if "</nav>" in line:
                break
    return tabs


def tab_aliases(switch):
    routes = switch.partition("const routes = {")[2].partition("};")[0]
    aliases = dict(re.findall(r'(\w+):\s*"(\w+)"', routes)) if "routes[tabName]" in switch else {}
    for checks, target in re.findall(r'if \(([^)]+)\) \{\s*targetTab = "(\w+)"', switch):
        aliases.update(dict.fromkeys(re.findall(r'targetTab === "(\w+)"', checks), target))
    return aliases


def hook_shim_summary(crates, production):
    registry = production(crates / "fw-hooks/src/registry.rs")
    clients = re.findall(r'Client::\w+\s*=>\s*"([a-z]+)"',
                         registry.split("fn name(", 1)[1].split("}", 1)[0])
    modes = registry.partition("const HOOK_MODES:")[2].partition("];")[0]
    guards = dict(re.findall(r'const (\w+):\s*&str\s*=\s*"(\w+)"',
                             production(crates / "fw-hooks/src/guards.rs")))
    names = []
    for raw in re.findall(r'(?:guard|independent)\(\s*("[\w]+"|[\w:]+),', modes):
        if raw.startswith('"'):
            names.append(raw.strip('"'))
        elif raw.startswith("guards::"):
            names.append(guards[raw.split("::", 1)[1]])
        elif raw.endswith("::MODULE_NAME"):
            mod = raw.split("::", 1)[0]
            names.append(re.search(r'const MODULE_NAME:\s*&str\s*=\s*"(\w+)"',
                                   production(crates / f"fw-hooks/src/{mod}.rs"))[1])
    return clients, names


def tauri_ipc_summary(root, production):
    src = root / "desktop/src-tauri/src"
    per_file = {}
    total = 0
    for path in sorted(src.rglob("*.rs")):
        cmds = re.findall(r"#\[tauri::command(?:\([^]]*\))?\]\s*(?:#\[[^]]+\]\s*)*"
                          r"(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+(\w+)", production(path))
        if cmds:
            per_file[path.relative_to(src).as_posix()] = len(cmds)
            total += len(cmds)
    panel_ipc = production(src / "panel_ipc.rs") if (src / "panel_ipc.rs").is_file() else ""
    panel_body = re.sub(
        r"(?m)^\s*//[^\n]*",
        "",
        panel_ipc.partition("pub const PANEL_ROUTES:")[2].partition("];")[0],
    )
    panel_routes = len(re.findall(
        r'\(\s*"(?:GET|POST|PUT|PATCH|DELETE)",\s*(?:"/v1/[^"]+"|[A-Za-z_][\w:]*),\s*(?:true|false)\s*\)',
        panel_body,
    ))
    parts = [f"`{name}` ({count})" for name, count in per_file.items()]
    return total, parts, panel_routes


def daemon_stores(crates, production):
    source = production(crates / "fw-daemon/src/store_registry.rs")
    body = source.split("pub const STORES:", 1)[1].split("];", 1)[0]
    rows = []
    for sid, rel_path, authority, owner, tombstone in re.findall(
        r'store!\(\s*"([^"]+)",\s*"([^"]+)",\s*(\w+),\s*"([^"]+)",\s*([^)]+)\)', body
    ):
        if tombstone.strip() == "None":
            scope = "external" if rel_path.startswith("<") else "state_dir"
            rows.append((sid, rel_path, scope, authority, owner))
    return rows


def storage_table(crates, production, table):
    rows = [[f"`{path}`", scope, authority, f"`{owner}`"]
            for _, path, scope, authority, owner in daemon_stores(crates, production)]
    return table(["Path (from `store_registry.rs`)", "Root scope", "Authority", "Owner module"], rows)
