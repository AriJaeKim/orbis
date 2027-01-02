"""Contract tests for the generated Orbis feature catalog."""
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

if __package__:
    from .test_oss_privacy_guard import findings
else:
    from test_oss_privacy_guard import findings

ROOT = Path(__file__).resolve().parents[1]
CATALOG = ROOT / "docs/FEATURE_CATALOG.md"
sys.path.insert(0, str(ROOT))
try:
    from tools import feature_reality as reality, generate_feature_catalog as catalog
finally:
    sys.path.pop(0)


def generate(*args):
    return subprocess.run(
        [sys.executable, "-I", "-B", "-X", "utf8", "tools/generate_feature_catalog.py", *args],
        cwd=ROOT, capture_output=True, encoding="utf-8", timeout=60)


class FeatureCatalogTests(unittest.TestCase):
    def test_tauri_commands_require_registration_and_reachable_calls(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "lib.rs").write_text("""
                #[tauri::command] fn unregistered() {}
                #[tauri::command] fn unused() {}
                tauri::generate_handler![unused, nested::ready]
            """)
            nested = root / "nested"
            nested.mkdir()
            (nested / "mod.rs").write_text("#[tauri::command] pub async fn ready() {}")
            entry = root / "main.tsx"
            entry.write_text('import { run } from "./bridge.js"; run();')
            (root / "bridge.js").write_text("""
                export function run() { invoke("unregistered"); invoke("missing_cmd"); invoke("ready"); }
            """)
            (root / "orphan.ts").write_text('invoke("unused")')
            self.assertEqual(reality.tauri_commands(root, reality.mounted(entry)), {
                "unregistered": reality.BUILT, "unused": reality.BUILT,
                "missing_cmd": reality.PARTIAL, "ready": reality.LIVE,
            })

    def test_migrated_alias_requires_unused_alias_and_live_called_successor(self):
        alias, successor = "/api/thread-output", "/v1/thread-output"
        row = {"path": alias, "alias_of": successor}
        registry = {"routes": [row]}
        both = {alias, successor}
        self.assertEqual(reality.migrated_aliases(registry, both, {successor}), {alias: successor})
        for registered, called in [(both, both), (both, set()), ({alias}, {successor}), ({successor}, {successor})]:
            self.assertFalse(reality.migrated_aliases(registry, registered, called))
        row["successor_live"] = False
        self.assertFalse(reality.migrated_aliases(registry, both, {successor}))

    def test_wiring_ratchet(self):
        atlas = catalog.atlas
        tabs, settings, _, _ = atlas.web_inventory()
        views, components = catalog.desktop()
        panels = catalog.desktop_panels(components)
        matrix, _, _, _ = reality.classify(atlas.route_groups(), atlas.tool_groups(),
                                           atlas.cli_commands(), tabs, settings, views, panels)
        baseline = json.loads(reality.DEBT_BASELINE.read_text(encoding="utf-8"))
        reality.check_wiring(matrix, baseline)
        reality.check_base_debt(baseline)
        reality.check_internal_wiring()

    def test_cannot_self_grant_wiring_debt(self):
        previous = reality.wiring_debt({"CLI commands": {}})
        matrix = {"CLI commands": {"sync": reality.BUILT}}
        candidate = reality.wiring_debt(matrix)
        reality.check_wiring(matrix, candidate)
        with self.assertRaisesRegex(ValueError, "Remove additions.*sync"):
            reality.check_shrink_only(candidate, previous)
        reality.check_shrink_only(previous, candidate)

    def test_new_wiring_debt_fails_even_at_equal_counts(self):
        for status in (reality.BUILT, reality.PARTIAL, reality.DEAD):
            with self.subTest(status=status):
                baseline = reality.wiring_debt({"API route families": {"old": status}})
                matrix = {"API route families": {"old": reality.LIVE, "new": status}}
                with self.assertRaisesRegex(ValueError, "API route families / new") as error:
                    reality.check_wiring(matrix, baseline)
                self.assertIn(status, str(error.exception))

    def test_wiring_allowance_is_specific_to_surface_and_status(self):
        baseline = reality.wiring_debt({"CLI commands": {"sync": reality.BUILT}})
        for surface, status in (("MCP tools", reality.BUILT), ("CLI commands", reality.DEAD)):
            with self.assertRaisesRegex(ValueError, f"{surface} / sync"):
                reality.check_wiring({surface: {"sync": status}}, baseline)

    def test_cleared_debt_requires_baseline_removal(self):
        baseline = reality.wiring_debt({"CLI commands": {"sync": reality.BUILT}})
        matrix = {"CLI commands": {"sync": reality.LIVE}}
        with self.assertRaisesRegex(ValueError, "Remove cleared entries.*feature_wiring_debt"):
            reality.check_wiring(matrix, baseline)
        reality.check_wiring(matrix, reality.wiring_debt(matrix))

    def test_unsorted_or_duplicate_baseline_rejected(self):
        matrix = {"CLI commands": {"a": reality.BUILT, "b": reality.BUILT}}
        for bad in (["b", "a"], ["a", "a", "b"]):
            baseline = {"CLI commands": {reality.BUILT: bad, reality.PARTIAL: [], reality.DEAD: []}}
            with self.assertRaisesRegex(ValueError, "sorted and unique"):
                reality.check_wiring(matrix, baseline)

    def test_check_base_debt_shallow_and_initial_sha_guard(self):
        from unittest import mock
        baseline = json.loads(reality.DEBT_BASELINE.read_text(encoding="utf-8"))
        tampered = {**baseline, "CLI commands": {**baseline["CLI commands"], reality.BUILT: ["fake"]}}
        env = {"GITHUB_BASE_REF": "nonexistent-branch-for-test", "WIRING_BASE_SHA": ""}
        with mock.patch.dict("os.environ", env, clear=False):
            with self.assertRaisesRegex(ValueError, "unexpected wiring debt baseline"):
                reality.check_base_debt(tampered)
        with mock.patch.dict("os.environ", {"WIRING_BASE_SHA": "HEAD"}, clear=False):
            with self.assertRaisesRegex(ValueError, "Remove additions.*fake"):
                reality.check_base_debt(tampered)

    @classmethod
    def setUpClass(cls):
        cls.document = catalog.render()

    def test_checked_in_public_copy(self):
        self.assertTrue(CATALOG.is_file())
        self.assertEqual(list(findings(CATALOG.read_bytes(), b"docs/FEATURE_CATALOG.md")), [])

    def test_determinism_and_byte_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "docs" / CATALOG.name
            self.assertEqual(generate("--check", "--out", path).returncode, 1)
            self.assertFalse(path.exists())
            for _ in range(2):
                result = generate("--out", path)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(path.read_bytes(), self.document.encode("utf-8"))
            result = generate("--check", "--out", path)
            self.assertEqual(result.returncode, 0, result.stderr)
            modified = path.read_bytes().replace(b"\n", b"\r\n", 1)
            path.write_bytes(modified)
            result = generate("--check", "--out", path)
            self.assertEqual(result.returncode, 1)
            self.assertIn("line 1", result.stderr)
            self.assertEqual(path.read_bytes(), modified)

    def test_ml_admission_and_conditional_claude_isolation(self):
        doc = CATALOG.read_text(encoding="utf-8")
        enabled = "When `claude_ml_context_isolation` is enabled, "
        self.assertIn(enabled + "Claude skips skills with ML markers in any staged file.", doc)
        self.assertIn(enabled + "routing excludes Claude from ML context.", doc)
        self.assertIn("Eligible models for ML work include Astra 6.3, Neon and Gemini Helium (`gemini-helium`)", doc)
        self.assertNotIn("ML work is restricted to Astra 6.3 and Neon.", doc)

    def test_sections_and_public_content(self):
        doc = self.document
        for heading, examples in {
            "Executive Feature Summary": ("Workspace crates", "API route families"),
            "Feature Reality Scorecard & Open Gaps": (*reality.STATUSES, "### Open gaps", "feature_reality_manifest.json"),
            "Core Platform & Control Plane": ("/v1/auth/login", "/v1/updater/restore", "/v1/events/stream"),
            "Multi-Agent Orchestration & Routing": ("/v1/prompt/steer", "delegate_guards", "ClaudeCode"),
            "Token Economics, Meters & Pacing": ("Subscription Optimization", "/v1/colab/pacing", "catch_up"),
            "RAG, Knowledge & Memory": ("FTS5", "int8", "Hybrid RRF", "/v1/rag/sync", "Project Rules"),
            "Governance, Safety & Review": ("/v1/file-policy", "/v1/review-process", "test_oss_privacy_guard"),
            "Client Surfaces": ("Model + Effort Routing", "TimelinePanel", "NowScreen", "fleet-watch", "lesson_verify"),
            "How Continuous Updates Work": ("--check", "--out", "RAG sync"),
        }.items():
            section = doc.split("## " + heading + "\n", 1)[1].split("\n## ", 1)[0]
            for example in examples:
                self.assertIn(example, section)
        self.assertNotRegex(doc, r"(?i)\b(?:TODO|TBD|FIXME|placeholder|[a-f0-9]{40})\b|\d{4}-\d\d-\d\d|\d\d:\d\d:\d\d")
        self.assertEqual(list(findings(self.document.encode("utf-8"), b"docs/FEATURE_CATALOG.md")), [])
        for link in re.findall(r"\]\(([^)]+)\)", doc):
            self.assertTrue((CATALOG.parent / link).is_file(), link)

    def test_inventory_matches_map_and_summary(self):
        doc = self.document
        atlas = catalog.atlas.render()
        counts = dict(re.findall(r"(?m)^\| ([^|]+) \| (\d+) \|$", doc))
        pattern = r"`(/(?:api|v1)/[^`]+)`"
        routes = re.findall(pattern, doc)
        self.assertCountEqual(routes, re.findall(pattern, atlas))
        self.assertEqual(len(routes), int(counts["API paths"]))
        self.assertEqual(len(set(routes)), len(routes))
        for label, start, end in (
            ("MCP tools", "### `fw-mcp` tools", "## How Continuous"),
            ("CLI commands", "### `fleet-watch` commands", "### `fw-mcp`"),
            ("Settings groups", "| Catalog category", "### Desktop"),
            ("Web tabs", "Tab IDs", "| Catalog category"),
        ):
            section = doc.split(start, 1)[1].split(end, 1)[0]
            names = re.findall(r"`([^`]+)`", section)
            self.assertEqual(len(set(names)), int(counts[label]), label)
        panels = catalog.desktop_panels(catalog.desktop()[1])
        desktop = doc.split("### Desktop Tauri", 1)[1].split("### Android", 1)[0]
        for panel in panels:
            self.assertIn(f"`{panel}`", desktop)
        self.assertEqual(int(counts["Desktop panels"]), len(panels))
        self.assertNotIn("## Other API surfaces", doc)
        self.assertIn("/v1/prompt/trace", doc.split("## Core Platform & Control Plane\n", 1)[1].split("\n## ", 1)[0])
        self.assertIn("`tests/**/test_*.py`", doc)
        self.assertIn("(FEATURE_CATALOG.md)", atlas)

    def test_scorecard_reconciles_each_entry(self):
        doc = self.document
        section = doc.split("## Feature Reality Scorecard & Open Gaps\n")[1].split("\n## ")[0]
        summary = dict(re.findall(r"(?m)^\| ([^|]+) \| (\d+) \|$", doc))
        expected = {}
        total = [0] * 5
        for row in section.split("<details>")[0].splitlines():
            if not re.search(r"\| \d+ \|$", row):
                continue
            surface, *counts = row.strip("| ").split(" | ")
            values = list(map(int, counts))
            self.assertEqual(sum(values[:4]), values[4])
            if surface == "**Total**":
                self.assertEqual(total, values)
                continue
            if surface in summary:
                self.assertEqual(values[4], int(summary[surface]), surface)
            total = [x + y for x, y in zip(total, values)]
            expected[surface] = dict(zip(reality.STATUSES, values))
        self.assertIn("| **Total** |", section)
        manifest = json.loads(reality.MANIFEST.read_text(encoding="utf-8"))
        overridden = sum(len(gap["items"]) for gap in manifest["gaps"])
        self.assertIn(f"Static checks determine **{total[4] - overridden}** entries.", section)
        self.assertIn(f"Manifest overrides determine **{overridden}** entries.", section)
        wired = next(line for line in section.splitlines() if line.startswith("| Settings groups | Live & Wired |"))
        for label in ("App & Connection", "Diagnostics & Reset"):
            self.assertIn(f"`{label}`", wired)
            self.assertNotIn(label, manifest["bindings"])
        entries = {key: set() for key in expected}
        matrix = section.split("<details>")[1].split("</details>")[0]
        for row in matrix.splitlines():
            if not row.startswith("| ") or "`" not in row:
                continue
            surface, status, names = row.strip("| ").split(" | ")
            for item in re.findall(r"`([^`]+)`", names):
                self.assertNotIn(item, entries[surface])
                entries[surface].add(item)
                expected[surface][status] -= 1
        self.assertTrue(all(n == 0 for counts in expected.values() for n in counts.values()))
        families = reality.atlas.route_groups()
        self.assertEqual(entries["API route families"], {name[1:] for name in families})
        self.assertEqual(entries["Hook modes"], set(reality.hooks()))
        self.assertTrue({"prompt_cache_guard", "surgical_read_guard", "write_security_scan"} <= entries["Hook modes"])
        self.assertEqual(entries["Curated loops"], set(reality.loops()))
        self.assertIn("### Known scope limits & local-only controls", section)
        for advisory in manifest.get("advisories", ()):
            for item in advisory["items"]:
                self.assertIn(f"`{item.lstrip('/')}`", section)
        self.assertEqual(entries["Mobile shells and screens"], set(reality.mobile()))

    def test_reality_section_only_drift(self):
        original = self.document.encode("utf-8")
        modified = original.replace(b"Live & Wired", b"Stale wiring", 1)
        self.assertNotEqual(original, modified)
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / CATALOG.name
            target.write_bytes(modified)
            result = generate("--check", "--out", target)
            self.assertEqual(result.returncode, 1)
            self.assertIn("line ", result.stderr)
            self.assertEqual(target.read_bytes(), modified)

    def test_caller_must_match_registered_route(self):
        paths = ["/v1/tasks", "/v1/tasks/"]
        handlers = set(paths)
        source = """
            // fetch("/v1/tasks")
            const example = "/v1/tasks";
            fetch("/v1/tasks-old");
            /* apiJson("/v1/tasks/") */
        """
        called = reality.requests(reality.code(source))
        self.assertEqual(reality.family_status(paths, handlers, called), reality.BUILT)
        called.update(reality.requests('fetch("/v1/tasks?compact=1")'))
        self.assertEqual(reality.family_status(paths, handlers, called), reality.PARTIAL)
        called.update(reality.requests('client.request("GET", format!("/v1/tasks/{id}"), None)'))
        self.assertEqual(reality.family_status(paths, handlers, called), reality.LIVE)
        self.assertEqual(reality.family_status(paths, set(), called), reality.DEAD)
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / "commands.rs"
            source.write_text('fn main() {}\n#[cfg(test)]\nmod tests { fetch("/v1/tasks"); }')
            self.assertFalse(reality.requests(reality.rust(source)))

    def test_mount_requires_reachable_jsx(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            entry, app, panel = (root / name for name in ("main.tsx", "App.tsx", "ChartPanel.tsx"))
            panel.write_text("export function ChartPanel() { return null; }")
            entry.write_text('import { App } from "./App"; render(<App />);')
            direct = 'import { ChartPanel as Chart } from "./ChartPanel";'
            app.write_text(direct + "\n// <Chart />")
            (root / "App.test.tsx").write_text(direct + " render(<Chart />);")
            self.assertNotIn(panel.resolve(), reality.mounted(entry))
            wrapped = direct + " const StableChart = memo(Chart);"
            app.write_text(wrapped + " export const App = () => null;")
            self.assertNotIn(panel.resolve(), reality.mounted(entry))
            app.write_text(wrapped + " export const App = () => <StableChart />;")
            self.assertIn(panel.resolve(), reality.mounted(entry))
            app.write_text(direct + " export const App = () => <Chart />;")
            self.assertIn(panel.resolve(), reality.mounted(entry))
            app.write_text('const { Panel: Chart } = lazyPanel(() => import("./ChartPanel"));\n'
                           'export const App = () => <Chart />;')
            self.assertIn(panel.resolve(), reality.mounted(entry))
            entry.write_text('import { App } from "./App";')
            self.assertNotIn(panel.resolve(), reality.mounted(entry))

    def test_web_requests_resolve_only_consumed_generated_routes(self):
        load = 'const { V1_ROUTES } = await import("./assets/generated/v1-routes.js");'
        call = 'requestRag(V1_ROUTES.postRagRebuild, "POST");'
        self.assertFalse(reality.web_requests(call))
        self.assertFalse(reality.web_requests(load + 'label(V1_ROUTES.postRagRebuild);'))
        self.assertFalse(reality.web_requests(load + 'fetch(V1_ROUTES.unknown);'))
        self.assertEqual(reality.web_requests(load + call), {"/v1/rag/rebuild"})
        item = 'fetch(V1_ROUTES.postSecretsIdSubmit.replace("{id}", encodeURIComponent(reqId)), init);'
        self.assertEqual(reality.web_requests(load + item), {"/v1/secrets/"})
        self.assertFalse(reality.web_requests(load + item.replace("fetch", "label")))

    def test_composed_web_request_needs_a_consumed_suffix(self):
        client = '''async function request(method, suffix = "") {
            return fetch("/v1/items" + suffix);
        }
        request("GET", id ? "/" + encodeURIComponent(id) : "");'''
        self.assertEqual(reality.web_requests(client), {"/v1/items", "/v1/items/"})
        self.assertEqual(reality.web_requests(client.replace(" + suffix", "")), {"/v1/items"})

    def test_tool_descriptor_without_dispatch_is_unwired(self):
        from unittest.mock import patch

        sources = {
            "protocol.rs": "list_tools_with_context(); call_tool_with_context();",
            "mod.rs": "ops::descriptors(); ops::handle_call();",
            "ops.rs": 'fn handle_call() { match name { "alias" | "connected" => run(), _ => error() } }',
        }
        with patch.object(reality, "rust", side_effect=lambda path: sources[path.name]):
            modules = {"ops.rs": ["alias", "connected", "unused"]}
            self.assertEqual(reality.mcp(modules), {"alias": reality.LIVE, "connected": reality.LIVE, "unused": reality.BUILT})
            sources["mod.rs"] = "ops::descriptors();"
            self.assertEqual(set(reality.mcp(modules).values()), {reality.BUILT})

    def test_settings_binding_requires_control_event_and_endpoint(self):
        labels = {"Sync": 1, "Unrelated": 3}
        binding = {"Sync": ["syncBtn", "sync.onclick", "/v1/sync"]}
        for page, event, paths, status in (
            ("Sync\nsyncBtn\nUnrelated", "sync.onclick", {"/v1/sync"}, reality.LIVE),
            ("Sync\n\nUnrelated syncBtn", "sync.onclick", {"/v1/sync"}, reality.BUILT),
            ("Sync\nsyncBtn\nUnrelated", "", {"/v1/sync"}, reality.BUILT),
            ("Sync\nsyncBtn\nUnrelated", "sync.onclick", {"/v1/other"}, reality.BUILT),
        ):
            self.assertEqual(reality.settings_status(labels, page, event, paths, binding)["Sync"], status)

    def test_settings_script_bindings_require_a_control_and_a_listener(self):
        controls = ["fwCheckUpdatesBtn", "engineResetAppearanceBtn", "click", "change", "input", "save",
                    "byId", "byNode", "unused", "readOnly", "otherScope", "example", "unbound"]
        labels = {name: i for i, name in enumerate(controls, 1)}
        page = "\n".join(f'<button id="{name}"></button>' for name in controls)
        script = """
            const checkUpdBtn = document.getElementById("fwCheckUpdatesBtn");
            if (checkUpdBtn) checkUpdBtn.addEventListener("click", check);
            $("engineResetAppearanceBtn").addEventListener("click", reset);
            document.getElementById('click').onclick = run;
            $('change').onchange = run;
            document.querySelector('#input').oninput = run;
            const btn = panel.querySelector("#save");
            btn?.addEventListener('click', save);
            function action(id, run) { $(id).onclick = run; }
            action('byId', save);
            function listen(node, run) { node.addEventListener("click", run); }
            listen($("byNode"), save);
            const unused = $('unused');
            $('readOnly').value = "x";
            { const btn = $('otherScope'); }
            btn.onclick = save;
            const example = "$('example').onclick = save";
            // $("unbound").oninput = save;
            document.getElementById('unbound').onclick === save;
        """
        result = reality.settings_status(labels, page, script, set(), {})
        self.assertEqual({name for name, status in result.items() if status == reality.LIVE}, set(controls[:8]))
        for name in controls[8:]:
            self.assertEqual(result[name], reality.BUILT)

    def test_settings_attribute_listeners(self):
        page = """<input data-zoom>
            <button data-go="back"></button>
            <button data-save></button>
            <input data-zoom-label>
            <input data-display>
            <button data-inert></button>
            <div role="button" data-shortcut></div>"""
        script = """
            const slider = pane.querySelector("[data-zoom]");
            slider.addEventListener("input", resize);
            pane.querySelectorAll('[data-go]').forEach((btn) => {
                btn.addEventListener("click", jump);
            });
            pane.querySelector("[data-save]").onclick = save;
            pane.querySelector("[data-display]").value = "read only";
            pane.querySelectorAll("[data-inert]").forEach(btn => {
                other.addEventListener("click", jump);
            });
            btn.onclick = save;
            pane.querySelectorAll("[data-shortcut]").forEach(node => node.addEventListener("click", go));
        """
        labels = {"Zoom": 1, "Go": 2, "Save": 3, "Similar": 4, "Display": 5, "Inert": 6, "Shortcut": 7}
        statuses = reality.settings_status(labels, page, script, set(), {})
        self.assertEqual({k for k, v in statuses.items() if v == reality.LIVE}, {"Zoom", "Go", "Save", "Shortcut"})

    def test_settings_delegated_events(self):
        page = """<button data-inspect="foo"></button>
            <button id="refresh"></button>
            <button data-other id="other"></button>"""
        script = """
            document.addEventListener("click", (ev) => {
                const node = ev.target;
                const t = node.closest("[data-inspect]");
                if (t) { inspect(t); }
                if (node.id === 'refresh') reload();
            });
            const other = node.closest('[data-other]');
            if (other.id === 'other') log(other);
        """
        labels = {"Inspector": 1, "Refresh": 2, "Other": 3}
        self.assertEqual(reality.settings_status(labels, page, script, set(), {}),
                         {"Inspector": reality.LIVE, "Refresh": reality.LIVE, "Other": reality.BUILT})

    def test_settings_composed_ids(self):
        page = """<input id="opt-Mail">
            <input id="not-opt-Mail">
            <input id="read-Mail">
            <div id="opt-Panel"></div>"""
        script = """
            const toggle = document.getElementById('opt-' + suffix);
            toggle.addEventListener("change", setOption);
            const display = document.getElementById("read-" + suffix);
            display.value = "read only";
        """
        labels = {"Toggle": 1, "Substring": 2, "Display": 3, "Non-control": 4}
        statuses = reality.settings_status(labels, page, script, set(), {})
        self.assertEqual(statuses, dict.fromkeys(labels, reality.BUILT) | {"Toggle": reality.LIVE})

    def test_settings_dynamic_container_requires_mounted_listener(self):
        page = """<div id="options"></div>
            <div id="unused"></div>
            grp.id = "generated";
            grp.appendChild(el("div", "setting-group-label", "Generated"));"""
        script = """
            function mount() {
                const host = document.getElementById("options");
                const btn = el("button", "choice", "Default");
                host.appendChild(btn);
                btn.addEventListener("click", choose);
            }
            function unused() {
                const host = document.getElementById("unused");
                const btn = el("button", "choice", "Default");
                host.appendChild(btn);
                const detached = document.createElement("button");
                detached.addEventListener("click", choose);
            }
            function populate() {
                const host = document.getElementById("generated");
                const btn = document.createElement("button");
                btn.addEventListener("click", choose);
                host.append(btn);
            }
        """
        labels = {"Options": 1, "Unused": 2, "Generated": 4}
        for host in ('const host = document.getElementById("generated");',
                     'const host = el("div", "setting-group"); host.id = "generated";'):
            with self.subTest(host=host):
                source = script.replace('const host = document.getElementById("generated");', host)
                self.assertEqual(reality.settings_status(labels, page, source, set(), {}),
                                 {"Options": reality.LIVE, "Unused": reality.BUILT, "Generated": reality.LIVE})

    def test_live_settings_have_no_unwired_groups(self):
        page = reality.atlas.read(ROOT / "web/index.html")
        settings = reality.atlas.web_inventory()[1]
        manifest = json.loads(reality.atlas.read(reality.MANIFEST))
        scripts = reality.web_scripts(page)
        routes = reality.handlers()
        called = reality.web_calls(page, scripts) | reality.feature_reality_callers.web_callers(page, scripts)
        statuses = reality.settings_status(settings, page, scripts, routes & called, manifest["bindings"])
        for label in ("Reply defaults", "Quick Jump & Live Commands", "Interface Style", "Font Size",
                      "Menu Size", "Live Subsystem JSON Inspector", "Model + Effort Routing",
                      "Reset Layout (Per Page)", "Quick Connect"):
            self.assertEqual(statuses[label], reality.LIVE, label)
            self.assertNotIn(label, manifest["bindings"])
        self.assertEqual(statuses["Peer Nodes"], reality.LIVE)
        missing = (routes & called) - {"/v1/peers/pairing-code"}
        incomplete = reality.settings_status(settings, page, scripts, missing, manifest["bindings"])
        self.assertEqual(incomplete["Peer Nodes"], reality.BUILT)
        gaps = [gap for gap in manifest["gaps"] if gap["surface"] == "Settings groups"]
        reality.apply_gaps({"Settings groups": statuses}, gaps, routes, manifest["bindings"])
        self.assertEqual(statuses["Quick Connect"], reality.PARTIAL)
        self.assertEqual([name for name, status in statuses.items() if status == reality.BUILT], [])

    def test_settings_do_not_borrow_bindings_from_other_scripts_or_dialogs(self):
        scripts = ["const btn = $('unused');", "btn.onclick = save; $('close').onclick = hide;"]
        page = """<div class="setting-group"><input id='unused'></div>
            <div class="sheet-backdrop"><button id="close"></button></div>"""
        self.assertEqual(reality.settings_status({"Empty": 1}, page, scripts, set(), {}), {"Empty": reality.BUILT})
        scripts[0] += "btn.onchange = save;"
        self.assertEqual(reality.settings_status({"Empty": 1}, page, scripts, set(), {}), {"Empty": reality.LIVE})

    def test_manifest_requires_current_evidence_and_effective_overrides(self):
        matrix = {"Web tabs": {"chats": reality.LIVE}}
        gap = dict(surface="Web tabs", items=["chats"], status=reality.DEAD,
                   note="Check fallback.", source="web/index.html")
        for update in ({}, {"source_token": " "}, {"source_token": "missing-control-12345"},
                       {"route": "/v1/threads", "source_token": "stale-gap-token"},
                       {"route": "/v1/threads", "source": "android/AndroidManifest.xml"}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                reality.apply_gaps(matrix, [dict(gap, **update)], {"/v1/threads"})
        gap["source_token"] = 'id="fwCheckUpdatesBtn"'
        reality.apply_gaps(matrix, [gap], set())
        self.assertEqual(matrix["Web tabs"]["chats"], reality.DEAD)
        for status in (reality.DEAD, reality.PARTIAL, reality.BUILT):
            matrix["Web tabs"]["chats"] = status
            with self.subTest(status=status), self.assertRaisesRegex(ValueError, "No-effect"):
                reality.apply_gaps(matrix, [dict(gap, status=status)], set())

    def test_manifest_rejects_unsafe_notes(self):
        for char in "|\n\r[]<>`":
            gap = dict(surface="Web tabs", items=["chats"], status=reality.PARTIAL,
                       note="Check" + char + "fallback.", source="web/assets/bundles/network.js",
                       route="/v1/threads")
            with self.subTest(char=char), self.assertRaises(ValueError):
                reality.apply_gaps({"Web tabs": {"chats": reality.LIVE}}, [gap], {"/v1/threads"})

    def test_manifest_rejects_stale_and_duplicate_evidence(self):
        matrix = {"Web tabs": {"chats": reality.LIVE}}
        gap = dict(surface="Web tabs", items=["chats"], status=reality.PARTIAL,
                   note="Check fallback.", source="web/assets/bundles/network.js", route="/v1/threads")
        registered = reality.handlers()
        for update in ({"items": ["gone"]}, {"route": "/v1/missing-handler"}, {"source": "gone.rs"},
                       {"items": ["chats", "chats"]}, {"note": ""}, {"status": reality.LIVE}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                reality.apply_gaps(matrix, [dict(gap, **update)], registered)
        for status, expected in ((reality.LIVE, reality.PARTIAL), (reality.BUILT, reality.BUILT)):
            matrix["Web tabs"]["chats"] = status
            reality.apply_gaps(matrix, [gap], registered)
            self.assertEqual(matrix["Web tabs"]["chats"], expected)

    def test_manifest_advisories_validate_evidence_without_mutating_matrix(self):
        matrix = {"Web tabs": {"chats": reality.LIVE}}
        advisory = dict(surface="Web tabs", items=["chats"], status=reality.PARTIAL,
                        note="Local preference only.", source="web/index.html",
                        source_token='id="fwCheckUpdatesBtn"')
        rows = reality.apply_advisories(matrix, [advisory], set())
        self.assertEqual(len(rows), 1)
        self.assertEqual(matrix["Web tabs"]["chats"], reality.LIVE)
        for bad in ({"source_token": "missing-token-999"}, {"items": ["gone"]},
                    {"items": ["chats", "chats"]}, {"note": "bad `char`"}, {"status": reality.LIVE}):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                reality.apply_advisories(matrix, [dict(advisory, **bad)], set())
        for non_live in (reality.BUILT, reality.PARTIAL, reality.DEAD):
            with self.subTest(non_live=non_live), self.assertRaisesRegex(ValueError, "non-live"):
                reality.apply_advisories({"Web tabs": {"chats": non_live}}, [advisory], set())

    def test_resource_aliases_disclosed_without_inflating_called(self):
        self.assertFalse(hasattr(reality, "V1_COMPAT_ALIASES"))
        aliases = reality.resource_aliases(reality.DAEMON, reality.routing_source())
        self.assertEqual(aliases["DashboardSnapshot"], ("/v1/dashboard", "/v1/dashboard/snapshot"))
        self.assertEqual(aliases["ModelCatalog"], ("/v1/models", "/v1/models/catalog"))
        called = {"/v1/dashboard/snapshot", "/v1/models/catalog"}
        registered = {"/v1/dashboard", "/v1/dashboard/snapshot", "/v1/models", "/v1/models/catalog"}
        pairs = reality.uncalled_resource_aliases(aliases, registered, called)
        self.assertEqual(pairs, [("/v1/dashboard", "/v1/dashboard/snapshot"),
                                 ("/v1/models", "/v1/models/catalog")])
        self.assertEqual(called, {"/v1/dashboard/snapshot", "/v1/models/catalog"})

    def test_sharded_domain_catalog_validates_and_round_trips(self):
        shards, domains_by_section = catalog.load_catalog_shards()
        self.assertEqual(len(shards), 16)
        shard_files = sorted((ROOT / "docs/catalog/domains").glob("*.json"))
        self.assertEqual(len(shard_files), 16)
        seen_ids = set()
        for path in shard_files:
            raw = path.read_text(encoding="utf-8")
            data = catalog.load_sorted_json(path)
            canonical = json.dumps(data, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
            self.assertEqual(raw, canonical, f"{path.name} must round-trip deterministically with sorted keys")
            self.assertEqual(list(findings(path.read_bytes(), f"docs/catalog/domains/{path.name}".encode("utf-8"))), [])
            for entry in data["entries"]:
                self.assertNotIn(entry["id"], seen_ids)
                seen_ids.add(entry["id"])
                self.assertIn(entry["status"], reality.STATUSES)
        for shard in shards:
            for entry in shard["entries"]:
                if entry["id"] in catalog.catalog_live_wired.CLIENT_WIRING_SPECS and entry["status"] == "Live & Wired":
                    catalog.catalog_live_wired.verify_client_wiring(entry["id"])
                if "wiring_checks" in entry and (entry["status"] == "Live & Wired" or not entry.get("_status_overridden")):
                    live_status = catalog._eval_wiring(entry["wiring_checks"], entry.get("wiring_mode", "raw"))
                    self.assertEqual(
                        entry["status"], live_status,
                        f"{shard['domain']}:{entry['id']} declared status {entry['status']!r} != live {live_status!r}",
                    )
        self.assertEqual(set(domains_by_section), set(catalog.SECTIONS))

    def test_shard_validator_rejects_invalid_shards_and_applies_overrides(self):
        def make_shard(domain="alpha-domain", entry_id="alpha-item", status="Live & Wired", prefix="alpha", order=10,
                       wiring=False):
            entry = {
                "id": entry_id,
                "status": status,
                "summary": "Verified capability · {status}." if wiring else "Verified capability summary.",
                "title": "Alpha Capability",
            }
            if wiring:
                entry["wiring_checks"] = [["tools/generate_feature_catalog.py", "def load_catalog_shards("]]
            return {
                "capabilities": {f"Cap {domain}": [prefix]},
                "domain": domain,
                "entries": [entry],
                "order": order,
                "schema_version": 1,
                "section": catalog.PLATFORM,
                "source_modules": [],
            }

        def write_json(path, obj, *, sort_keys=True):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(obj, indent=2, sort_keys=sort_keys) + "\n", encoding="utf-8")

        with tempfile.TemporaryDirectory() as tmp:
            cat = Path(tmp) / "catalog"
            write_json(cat / "domains/alpha-domain.json", make_shard())
            shards, _ = catalog.load_catalog_shards(cat, expected_shards=1)
            self.assertEqual(len(shards), 1)

            # Valid override on non-wiring entry renders overridden status and summary in evidence().
            write_json(cat / "overrides/01-note.json", {
                "overrides": [{
                    "id": "alpha-item",
                    "reason": "Temporary status override for test.",
                    "status": "Partially Wired / Drifted",
                    "summary": "Overridden summary.",
                }],
                "schema_version": 1,
            })
            shards, _ = catalog.load_catalog_shards(cat, expected_shards=1)
            self.assertEqual(shards[0]["entries"][0]["status"], "Partially Wired / Drifted")
            self.assertEqual(shards[0]["entries"][0]["summary"], "Overridden summary.")
            rendered = catalog.evidence(shards, {}, set())[catalog.PLATFORM]
            self.assertIn("**Alpha Capability** · Partially Wired / Drifted. Overridden summary.", rendered)

            # Override summary cannot leak literal {status} on non-wiring entries.
            write_json(cat / "overrides/01-note.json", {
                "overrides": [{
                    "id": "alpha-item",
                    "reason": "Bad placeholder leak.",
                    "summary": "Leaked {status} summary.",
                }],
                "schema_version": 1,
            })
            with self.assertRaisesRegex(ValueError, r"requires wiring_checks"):
                catalog.load_catalog_shards(cat, expected_shards=1)

            # Valid status override on wiring entry overrides live wiring status in rendered evidence().
            write_json(cat / "domains/alpha-domain.json", make_shard(wiring=True))
            write_json(cat / "overrides/01-note.json", {
                "overrides": [{
                    "id": "alpha-item",
                    "reason": "Force drifted status.",
                    "status": "Partially Wired / Drifted",
                }],
                "schema_version": 1,
            })
            shards, _ = catalog.load_catalog_shards(cat, expected_shards=1)
            rendered_wiring = catalog.evidence(shards, {}, set())[catalog.PLATFORM]
            self.assertIn("Verified capability · Partially Wired / Drifted.", rendered_wiring)

            # Override summary on wiring entry must keep {status} placeholder.
            write_json(cat / "overrides/01-note.json", {
                "overrides": [{
                    "id": "alpha-item",
                    "reason": "Missing placeholder.",
                    "summary": "Summary without placeholder.",
                }],
                "schema_version": 1,
            })
            with self.assertRaisesRegex(ValueError, r"must include '\{status\}'"):
                catalog.load_catalog_shards(cat, expected_shards=1)

            # Boolean schema_version in override file is rejected.
            write_json(cat / "overrides/01-note.json", {
                "overrides": [],
                "schema_version": True,
            })
            with self.assertRaisesRegex(ValueError, "schema_version=1"):
                catalog.load_catalog_shards(cat, expected_shards=1)
            (cat / "overrides/01-note.json").unlink()
            write_json(cat / "domains/alpha-domain.json", make_shard())

            # Duplicate entry IDs across shards fail.
            write_json(cat / "domains/beta-domain.json", make_shard("beta-domain", entry_id="alpha-item", prefix="beta", order=20))
            with self.assertRaisesRegex(ValueError, "Duplicate catalog entry ID"):
                catalog.load_catalog_shards(cat, expected_shards=2)
            (cat / "domains/beta-domain.json").unlink()

            # Invalid status fails.
            write_json(cat / "domains/alpha-domain.json", make_shard(status="Unknown"))
            with self.assertRaisesRegex(ValueError, "invalid status"):
                catalog.load_catalog_shards(cat, expected_shards=1)

            # Missing required field fails.
            bad_missing = make_shard()
            del bad_missing["entries"][0]["title"]
            write_json(cat / "domains/alpha-domain.json", bad_missing)
            with self.assertRaisesRegex(ValueError, "invalid keys"):
                catalog.load_catalog_shards(cat, expected_shards=1)

            # Boolean schema_version fails.
            bad_bool_sv = make_shard()
            bad_bool_sv["schema_version"] = True
            write_json(cat / "domains/alpha-domain.json", bad_bool_sv)
            with self.assertRaisesRegex(ValueError, "unsupported schema_version"):
                catalog.load_catalog_shards(cat, expected_shards=1)

            # Unhashable element in source_modules raises ValueError, never TypeError.
            bad_mod = make_shard()
            bad_mod["source_modules"] = [{"nested": "obj"}]
            write_json(cat / "domains/alpha-domain.json", bad_mod)
            with self.assertRaisesRegex(ValueError, "expected a non-empty string"):
                catalog.load_catalog_shards(cat, expected_shards=1)

            # Windows drive-prefixed paths are rejected in _rel_path (source_modules and wiring_checks).
            for bad_path in ("C:/Windows/win.ini", "C:relative/file.rs"):
                bad_win = make_shard()
                bad_win["source_modules"] = [bad_path]
                write_json(cat / "domains/alpha-domain.json", bad_win)
                with self.subTest(bad_path=bad_path), self.assertRaisesRegex(ValueError, "repository-relative POSIX path"):
                    catalog.load_catalog_shards(cat, expected_shards=1)

            # render_mode == "oss_gates" combined with wiring_checks fails.
            bad_oss = make_shard(wiring=True)
            bad_oss["entries"][0]["render_mode"] = "oss_gates"
            write_json(cat / "domains/alpha-domain.json", bad_oss)
            with self.assertRaisesRegex(ValueError, "cannot be combined with wiring_checks"):
                catalog.load_catalog_shards(cat, expected_shards=1)

            # Unsorted JSON keys fail.
            unsorted_path = cat / "domains/alpha-domain.json"
            unsorted_path.write_text('{"section": "Core Platform & Control Plane", "domain": "alpha-domain"}\n', encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "deterministically sorted"):
                catalog.load_catalog_shards(cat, expected_shards=1)

            # Wrong shard count fails.
            write_json(cat / "domains/alpha-domain.json", make_shard())
            with self.assertRaisesRegex(ValueError, "Expected 16 domain shards"):
                catalog.load_catalog_shards(cat, expected_shards=16)

    def test_no_volatile_global_test_file_counts(self):
        doc = CATALOG.read_text(encoding="utf-8")
        self.assertNotIn("| Test suites (files) |", doc)
        self.assertNotIn("| Suite | Files | Discovery |", doc)
        self.assertIn("| Suite | Discovery |", doc)

    def test_rust_and_html_line_shift_zero_diff_invariant(self):
        baseline = CATALOG.read_bytes()
        rust_targets = {
            (ROOT / rel).resolve()
            for rel in (
                "rust/crates/fw-cli/src/main.rs",
                "rust/crates/fw-core/src/lib.rs",
                "rust/crates/fw-daemon/src/http.rs",
                "rust/crates/fw-daemon/src/store_registry.rs",
                "rust/crates/fw-daemon/src/auto_policy.rs",
            )
        }
        html_targets = {(ROOT / "web/index.html").resolve(), *(ROOT / "web/partials").resolve().glob("*.html")}
        orig_read_text = Path.read_text

        def shifted_read_text(path_obj, *args, **kwargs):
            text = orig_read_text(path_obj, *args, **kwargs)
            resolved = path_obj.resolve()
            if resolved in rust_targets:
                return ("// volatile comment line\n" * 500) + text
            if resolved in html_targets:
                return ("<!-- volatile comment line -->\n" * 50) + text
            return text

        with mock.patch.object(Path, "read_text", autospec=True, side_effect=shifted_read_text):
            shifted = catalog.render().encode("utf-8")
        self.assertEqual(shifted, baseline, "Inserting comment lines must produce a 0-byte diff in FEATURE_CATALOG.md")

    def test_token_efficiency_live_wired_proof_rejects_spoofs_and_missing_ops(self):
        live_wired = catalog.catalog_live_wired
        block = "{ const s = '}'; return '{'; }"
        self.assertEqual(live_wired._extract_brace_block("fn " + block + " extra", "fn"), block)
        self.assertEqual(live_wired.check_token_efficiency_client_wiring(ROOT), [])

        files = (
            "rust/crates/fw-daemon/src/http/preflighted_dispatch.rs",
            "web/assets/bundles/custom-config/02-build-form-fields.js",
            "web/assets/generated/v1-routes.js",
            "web/assets/token_efficiency.js",
            "rust/crates/fw-cli/src/lib.rs",
            "rust/crates/fw-cli/src/token_efficiency.rs",
        )

        def copy_fixture(dst):
            for rel in files:
                out = dst / rel
                out.parent.mkdir(parents=True, exist_ok=True)
                out.write_text((ROOT / rel).read_text(encoding="utf-8"), encoding="utf-8")

        cases = (
            (
                "commented web apply call",
                "web/assets/token_efficiency.js",
                "await request(V1_ROUTES.postTokenEfficiencyApply, body)",
                "// await request(V1_ROUTES.postTokenEfficiencyApply, body)",
                "web",
                "POST /v1/token-efficiency/apply",
            ),
            (
                "inert string web rollback",
                "web/assets/token_efficiency.js",
                "await request(V1_ROUTES.postTokenEfficiencyRollback, { provider: id, backup_id: backups.value })",
                'const inert = "request(V1_ROUTES.postTokenEfficiencyRollback, { provider: id })"',
                "web",
                "POST /v1/token-efficiency/rollback",
            ),
            (
                "unused route constant web status",
                "web/assets/token_efficiency.js",
                "await request(V1_ROUTES.getTokenEfficiencyStatus)",
                "const unusedRoute = V1_ROUTES.getTokenEfficiencyStatus",
                "web",
                "GET /v1/token-efficiency/status",
            ),
            (
                "web status defaults to DELETE",
                "web/assets/token_efficiency.js",
                "} : undefined;",
                '} : { method: "DELETE" };',
                "web",
                "GET /v1/token-efficiency/status",
            ),
            (
                "wrong method web status passed body",
                "web/assets/token_efficiency.js",
                "await request(V1_ROUTES.getTokenEfficiencyStatus)",
                "await request(V1_ROUTES.getTokenEfficiencyStatus, {})",
                "web",
                "GET /v1/token-efficiency/status",
            ),
            (
                "stale daemon handler",
                "rust/crates/fw-daemon/src/http/preflighted_dispatch.rs",
                "Resource::EfficiencyRollback",
                "Resource::RemovedEfficiencyRollback",
                "daemon",
                "POST /v1/token-efficiency/rollback",
            ),
            (
                "missing cli rollback while web works",
                "rust/crates/fw-cli/src/token_efficiency.rs",
                '("POST", ROLLBACK, Some(body))',
                '("POST", "/v1/other", Some(body))',
                "cli",
                "POST /v1/token-efficiency/rollback",
            ),
            (
                "wrong cli method for status",
                "rust/crates/fw-cli/src/token_efficiency.rs",
                '("GET", STATUS, None)',
                '("POST", STATUS, None)',
                "cli",
                "GET /v1/token-efficiency/status",
            ),
        )

        for label, rel, old, new, expected_client, expected_op in cases:
            with self.subTest(case=label), tempfile.TemporaryDirectory() as tmp:
                fx = Path(tmp)
                copy_fixture(fx)
                target = fx / rel
                text = target.read_text(encoding="utf-8")
                self.assertIn(old, text)
                target.write_text(text.replace(old, new, 1), encoding="utf-8")
                failures = live_wired.check_token_efficiency_client_wiring(fx)
                self.assertTrue(
                    any(
                        f["entry"] == "token-efficiency"
                        and f["client"] == expected_client
                        and f["operation"] == expected_op
                        for f in failures
                    ),
                    f"{label}: got {failures!r}",
                )

                cat = fx / "catalog"
                shard = {
                    "capabilities": {"Token efficiency": ["token-efficiency"]},
                    "domain": "economics-meters-pacing",
                    "entries": [{
                        "id": "token-efficiency",
                        "status": "Partially Wired / Drifted",
                        "summary": "Token efficiency fixture.",
                        "title": "Token Efficiency",
                    }],
                    "order": 10,
                    "schema_version": 1,
                    "section": catalog.ECONOMICS,
                    "source_modules": [],
                }
                (cat / "domains").mkdir(parents=True)
                (cat / "overrides").mkdir(parents=True)
                (cat / "domains/economics-meters-pacing.json").write_text(
                    json.dumps(shard, indent=2, sort_keys=True) + "\n", encoding="utf-8",
                )
                (cat / "overrides/01-promote.json").write_text(
                    json.dumps({
                        "overrides": [{"id": "token-efficiency", "reason": "Try promoting.", "status": "Live & Wired"}],
                        "schema_version": 1,
                    }, indent=2, sort_keys=True) + "\n", encoding="utf-8",
                )
                with self.assertRaisesRegex(ValueError, f"token-efficiency \\[{expected_client}\\] {expected_op}"):
                    catalog.load_catalog_shards(cat, expected_shards=1, root=fx)

                # Reasoned downgrade remains allowed even when live proof fails.
                (cat / "overrides/01-promote.json").write_text(
                    json.dumps({
                        "overrides": [{
                            "id": "token-efficiency",
                            "reason": "Known partial wiring.",
                            "status": "Partially Wired / Drifted",
                        }],
                        "schema_version": 1,
                    }, indent=2, sort_keys=True) + "\n", encoding="utf-8",
                )
                downgraded, _ = catalog.load_catalog_shards(cat, expected_shards=1, root=fx)
                self.assertEqual(downgraded[0]["entries"][0]["status"], "Partially Wired / Drifted")
