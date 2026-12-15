"""Contract tests for the generated Orbis feature catalog."""
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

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
                export function run() {
                    invoke("unregistered");
                    invoke("missing_cmd");
                    invoke("ready");
                }
            """)
            (root / "orphan.ts").write_text('invoke("unused")')
            self.assertEqual(reality.tauri_commands(root, reality.mounted(entry)), {
                "unregistered": reality.BUILT, "unused": reality.BUILT,
                "missing_cmd": reality.PARTIAL, "ready": reality.LIVE,
            })

    def test_wiring_ratchet(self):
        atlas = catalog.atlas
        tabs, settings, _, _ = atlas.web_inventory()
        views, components = catalog.desktop()
        panels = [n for group in components.values() for n in group if n.endswith("Panel")]
        matrix, _, _ = reality.classify(atlas.route_groups(), atlas.tool_groups(),
                                        atlas.cli_commands(), tabs, settings, views, panels)
        baseline = json.loads(reality.DEBT_BASELINE.read_text(encoding="utf-8"))
        reality.check_wiring(matrix, baseline)
        reality.check_base_debt(baseline)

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
            reality.check_base_debt(baseline)
            with self.assertRaisesRegex(ValueError, "unexpected wiring debt baseline"):
                reality.check_base_debt(tampered)
        with mock.patch.dict("os.environ", {"WIRING_BASE_SHA": "HEAD"}, clear=False):
            with self.assertRaisesRegex(ValueError, "Remove additions.*fake"):
                reality.check_base_debt(tampered)

    def test_checked_in(self):
        result = generate("--check")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_determinism_and_byte_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "docs" / CATALOG.name
            self.assertEqual(generate("--check", "--out", path).returncode, 1)
            self.assertFalse(path.exists())
            for _ in range(2):
                result = generate("--out", path)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(path.read_bytes(), CATALOG.read_bytes())
            result = generate("--check", "--out", path)
            self.assertEqual(result.returncode, 0, result.stderr)
            modified = path.read_bytes().replace(b"\n", b"\r\n", 1)
            path.write_bytes(modified)
            result = generate("--check", "--out", path)
            self.assertEqual(result.returncode, 1)
            self.assertIn("line 1", result.stderr)
            self.assertEqual(path.read_bytes(), modified)

    def test_sections_and_public_content(self):
        doc = CATALOG.read_text(encoding="utf-8")
        for heading, examples in {
            "Executive Feature Summary": ("Workspace crates", "API route families"),
            "Feature Reality Scorecard & Open Gaps": (*reality.STATUSES, "### Open gaps", "feature_reality_manifest.json"),
            "Core Platform & Control Plane": ("/v1/auth/login", "/v1/updater/restore", "/v1/events/stream"),
            "Multi-Agent Orchestration & Routing": ("/api/prompt/steer", "delegate_guards", "ClaudeCode"),
            "Token Economics, Meters & Pacing": ("Subscription Optimization", "/v1/colab/pacing", "catch_up"),
            "RAG, Knowledge & Memory": ("FTS5", "int8", "Hybrid RRF", "/v1/rag/sync", "Project Rules"),
            "Governance, Safety & Review": ("/v1/file-policy", "/v1/review-process", "test_oss_privacy_guard"),
            "Client Surfaces": ("Model + Effort Routing", "TimelinePanel", "FleetScreen", "fleet-watch", "lesson_verify"),
            "How Continuous Updates Work": ("--check", "--out", "RAG sync"),
        }.items():
            section = doc.split("## " + heading + "\n", 1)[1].split("\n## ", 1)[0]
            for example in examples:
                self.assertIn(example, section)
        self.assertNotRegex(doc, r"(?i)\b(?:TODO|TBD|FIXME|placeholder|[a-f0-9]{40})\b|\d{4}-\d\d-\d\d|\d\d:\d\d:\d\d")
        self.assertEqual(list(findings(CATALOG.read_bytes(), b"docs/FEATURE_CATALOG.md")), [])
        for link in re.findall(r"\]\(([^)]+)\)", doc):
            self.assertTrue((CATALOG.parent / link).is_file(), link)

    def test_inventory_matches_map_and_summary(self):
        doc = CATALOG.read_text(encoding="utf-8")
        atlas = (ROOT / "docs/ARCHITECTURE_MAP.md").read_text(encoding="utf-8")
        counts = dict(re.findall(r"(?m)^\| ([^|]+) \| (\d+) \|$", doc))
        pattern = r"`(/(?:api|v1)/[^`]+)`"
        routes = re.findall(pattern, doc)
        self.assertCountEqual(routes, re.findall(pattern, atlas))
        self.assertEqual(len(routes), int(counts["Route literals and prefixes"]))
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
        # Lowercase render helpers also end in Panel.tsx but are not React components.
        panels = [p.stem for p in (ROOT / "desktop/src").rglob("*Panel.tsx")
                  if p.stem[0].isupper() and "__tests__" not in p.parts]
        desktop = doc.split("### Desktop Tauri", 1)[1].split("### Android", 1)[0]
        self.assertCountEqual(panels, re.findall(r"`([A-Z]\w*Panel)`", desktop))
        self.assertEqual(int(counts["Desktop panels"]), len(panels))
        self.assertIn("(FEATURE_CATALOG.md)", atlas)

    def test_scorecard_reconciles_each_entry(self):
        doc = CATALOG.read_text(encoding="utf-8")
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
        self.assertTrue({"prompt_cache_guard", "surgical_read_guard"} <= entries["Hook modes"])
        self.assertEqual(entries["Curated loops"], set(reality.loops()))
        self.assertEqual(entries["Mobile shells and screens"], set(reality.mobile()))

    def test_reality_section_only_drift(self):
        original = CATALOG.read_bytes()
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
            app.write_text(direct + " export const App = () => <Chart />;")
            self.assertIn(panel.resolve(), reality.mounted(entry))
            app.write_text('const { Panel: Chart } = lazyPanel(() => import("./ChartPanel"));\n'
                           'export const App = () => <Chart />;')
            self.assertIn(panel.resolve(), reality.mounted(entry))
            entry.write_text('import { App } from "./App";')
            self.assertNotIn(panel.resolve(), reality.mounted(entry))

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
            "ops.rs": 'fn handle_call() { match name { "connected" => run(), _ => error() } }',
        }
        with patch.object(reality, "rust", side_effect=lambda path: sources[path.name]):
            modules = {"ops.rs": ["connected", "unused"]}
            self.assertEqual(reality.mcp(modules), {"connected": reality.LIVE, "unused": reality.BUILT})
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
        called = reality.web_calls(page, scripts)
        statuses = reality.settings_status(settings, page, scripts, routes & called, manifest["bindings"])
        for label in ("Reply defaults", "Quick Jump & Live Commands", "Interface Style", "Font Size",
                      "Menu Size", "Live Subsystem JSON Inspector", "Model + Effort Routing",
                      "Reset Layout (Per Page)", "Quick Connect"):
            self.assertEqual(statuses[label], reality.LIVE, label)
            self.assertNotIn(label, manifest["bindings"])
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
                       note="Check" + char + "fallback.", source="web/index.html", route="/v1/threads")
            with self.subTest(char=char), self.assertRaises(ValueError):
                reality.apply_gaps({"Web tabs": {"chats": reality.LIVE}}, [gap], {"/v1/threads"})

    def test_manifest_rejects_stale_and_duplicate_evidence(self):
        matrix = {"Web tabs": {"chats": reality.LIVE}}
        gap = dict(surface="Web tabs", items=["chats"], status=reality.PARTIAL,
                   note="Check fallback.", source="web/index.html", route="/v1/threads")
        registered = reality.handlers()
        for update in ({"items": ["gone"]}, {"route": "/v1/missing-handler"}, {"source": "gone.rs"},
                       {"items": ["chats", "chats"]}, {"note": ""}, {"status": reality.LIVE}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                reality.apply_gaps(matrix, [dict(gap, **update)], registered)
        matrix["Web tabs"]["chats"] = reality.LIVE
        reality.apply_gaps(matrix, [gap], registered)
        self.assertEqual(matrix["Web tabs"]["chats"], reality.PARTIAL)
        matrix["Web tabs"]["chats"] = reality.BUILT
        reality.apply_gaps(matrix, [gap], registered)
        self.assertEqual(matrix["Web tabs"]["chats"], reality.BUILT)


class HookLoopProofTests(unittest.TestCase):
    """Complete missing links in memory, then break one link at a time."""

    @classmethod
    def setUpClass(cls):
        cls.page = reality.atlas.read(ROOT / "web/index.html")
        cls.scripts = [s for s in reality.web_scripts(cls.page)
                       if any(f"function {name}(" in s for name in
                              ("toggleLiveHook", "saveLoopFromEditor", "saveActiveModalEntry"))]
        cls.sources = {}

    def classify(self, surface, edits=()):
        sources = {}
        scripts = self.scripts.copy()
        page = self.page

        def read(path):
            if path not in self.sources:
                self.sources[path] = reality.rust(path)
            return sources.get(path, self.sources[path])

        for file, before, after in edits:
            if file == "web":
                index = next(i for i, script in enumerate(scripts) if before in script)
                scripts[index] = scripts[index].replace(before, after, 1)
            elif file == "page":
                self.assertTrue(before in page, before)
                page = page.replace(before, after, 1)
            else:
                path = reality.CRATES / (file + ".rs") if file.startswith("fw-") else reality.DAEMON / (file + ".rs")
                original = read(path)
                self.assertTrue(before in original, (file, before))
                sources[path] = original.replace(before, after, 1)
        rows = []
        statuses = reality._proof(surface, page, scripts, rows, read)
        return statuses, {name: reason for _, names, reason in rows for name in re.findall(r"`([^`]+)`", names)}

    def test_real_source_gaps_distinguish_modes_and_prompts(self):
        hooks, reasons = self.classify("Hook modes", [
            ("fw-hooks/src/guards", "installed_switch(&cli.config, &cli.module)", "None"),
            ("page", 'id="fwCfgDlgForm"', 'id="unmounted"'),
        ])
        self.assertNotIn(reality.LIVE, hooks.values())
        self.assertIn("matching config consumer", reasons["guard_commands"])
        self.assertNotIn("compatible CLI event", reasons["guard_commands"])
        self.assertIn("compatible CLI event", reasons["usage_hook"])
        loops, reasons = self.classify("Curated loops", [("page", 'id="fwLoopEditForm"', 'id="unmounted"')])
        self.assertNotIn(reality.LIVE, loops.values())
        self.assertIn("canonical Rust prompt", reasons["rag_quality"])
        self.assertEqual({key for key in loops if "canonical Rust prompt" not in reasons[key]},
                         {"design_cohesiveness_auditor", "oss_competitor_harvest",
                          "model-capability-calibration", "polymath_investigation"})
        self.assertEqual(loops["dispatch_queue_tick"], reality.PARTIAL)

    def test_hook_requires_each_registration_consumer_and_handler(self):
        cli, guards, main = "fw-cli/src/hooks", "fw-hooks/src/guards", "fw-hooks/src/main"
        toggle = "web_host_routes/hooks_toggle"
        editor = """
  const hookEditForm = document.getElementById("fwHookEditForm");
  function renderHookEditors() {
    ["guard_commands", "guard_paths"].forEach(item =>
      addButton(item, () => openHookEditor(item)));
  }
  function openHookEditor(item) {
    hookEditForm.elements.hook.value = item;
  }
  async function saveHookFromEditor() {
    const {hook, config} = readFields(hookEditForm);
    await apiJson("/api/hooks/config", { method: "POST", body: JSON.stringify({hook, config}) });
  }
  hookEditForm.addEventListener("submit", () => saveHookFromEditor());
  renderHookEditors();
"""
        ready = [
            ("page", 'id="fwCfgDlgForm"', 'id="fwHookEditForm"></form><form id="fwCfgDlgForm"'),
            ("web", "  async function saveActiveModalEntry()", editor + "  async function saveActiveModalEntry()"),
            (cli, 'skill.join("hooks.json")', 'skill.join("hooks-config.json")'),
            ("web", 'jsonSubsystem: "hooks",\n      supportsDaemonApi: false',
             'jsonSubsystem: "hooks",\n      supportsDaemonApi: true'),
            ("web", 'if (schema.supportsDaemonApi && activeDomain === "schedules")',
             'if (activeDomain === "hooks") { await apiJson("/api/hooks/custom", '
             '{ method: "POST", body: JSON.stringify(values) }); } else if (activeDomain === "schedules")'),
            ("web_host_routes", "pub const API_HOOKS_TOGGLE_PATH",
             'pub const API_HOOKS_CONFIG_PATH: &str = "/api/hooks/config";\n'
             'pub const API_HOOKS_CUSTOM_PATH: &str = "/api/hooks/custom";\npub const API_HOOKS_TOGGLE_PATH'),
            ("http", "API_HOOKS_TOGGLE_PATH =>", "API_HOOKS_CONFIG_PATH => Some(Resource::HooksConfig),\n"
             "        API_HOOKS_CUSTOM_PATH => Some(Resource::HooksCustom),\n"
             "        API_HOOKS_TOGGLE_PATH =>"),
            ("http", "if res == Resource::HooksToggle {",
             "if res == Resource::HooksConfig { return respond_hooks_config(head); }\n"
             "    if res == Resource::HooksCustom { return respond_hooks_custom(head); }\n"
             "    if res == Resource::HooksToggle {"),
            (toggle, "pub(crate) fn respond_hooks_toggle(",
             'fn respond_hooks_config(head: &Head) -> Response {\n    let req = parse(head.body);\n'
             '    let path = match req.hook.as_str() {\n'
             '        "guard_commands" | "guard_paths" => dir.join("hooks-config.json"),\n'
             '        _ => return error(400, "unknown"),\n    };\n'
             '    let encoded = encode(req.config);\n    atomic(&path, &encoded, None)\n}\n'
             "fn respond_hooks_custom(head: &Head) -> Response {\n    store.create(head.body)\n}\n"
             "pub(crate) fn respond_hooks_toggle("),
        ]
        http = reality.rust(reality.DAEMON / "http.rs")
        for name in ("method_allowed", "preflight_head"):
            arm = http[http.index("fn " + name):].split("\n}", 1)[0]
            routes = "Resource::HooksConfig | Resource::HooksCustom | Resource::HooksToggle"
            ready.append(("http", arm, arm.replace("Resource::HooksToggle", routes)))
        result, reasons = self.classify("Hook modes", ready)
        self.assertEqual(result["guard_commands"], reality.LIVE, reasons)
        self.assertEqual(result["guard_paths"], reality.LIVE, reasons)
        for file, remove, reason, isolated in (
            (main, "| COMMANDS", "shim", True),
            (main, "guards::run(&cli)", "shim", False),
            (cli, '"guard_commands"', "CLI event", True),
            (cli, '("PreToolUse", true)', "CLI event", False),
            (guards, "COMMANDS => {", "config consumer", True),
            (guards, "commands::evaluate(", "config consumer", True),
            (guards, "installed_switch(&cli.config, &cli.module)", "config consumer", False),
            (toggle, '"guard_commands",', "mode handler", True),
            (toggle, 'dir.join("hooks-config.json")', "mode handler", False),
            ("http", "return respond_hooks_toggle(", "mode handler", False),
            ("web", 'fetch("/api/hooks/toggle"', "mounted hook editor", False),
            ("web", 'apiJson("/api/hooks/config"', "mounted hook editor", False),
            ("http", "return respond_hooks_config(", "mode handler", False),
            ("web", 'apiJson("/api/hooks/custom"', "custom hook creation", False),
            (toggle, "store.create(head.body)", "custom hook creation", False),
        ):
            with self.subTest(remove=remove):
                result, reasons = self.classify("Hook modes", [*ready, (file, remove, "")])
                self.assertEqual(result["guard_commands"], reality.BUILT)
                self.assertIn(reason, reasons["guard_commands"])
                if isolated:
                    self.assertEqual(result["guard_paths"], reality.LIVE)

    def test_loop_requires_persistence_editor_and_execution(self):
        name, peer = "design_cohesiveness_auditor", "polymath_investigation"
        service, runtime = "schedules/service", "runtime/daemon_loop"
        ready = [("web", "(item.enabled === true);", "(item.opted_in === true);"),
                 ("web", "runs: live && typeof live.effective_active",
                  "opted_in: live && live.opted_in, runs: live && typeof live.effective_active")]
        result, reasons = self.classify("Curated loops", ready)
        for item in (name, peer):
            self.assertEqual(result[item], reality.LIVE, reasons)
        for file, remove, reason in (
            ("modular_choices", "AUDITOR_ID => Some(AUDITOR_PROMPT.to_owned()),", "Rust prompt"),
            ("modular_choices", "AUDITOR_PROMPT.to_owned()", "Rust prompt"),
            ("modular_choices", "entry.enabled = Some(enabled);", "opt-in"),
            ("modular_choices", "let opted_in = ov.and_then(|o| o.enabled) == Some(true);", "opt-in"),
            ("modular_choices", "store.toggle_loop(&req,", "toggle handler"),
            ("http", "return respond_loops_catalog(", "catalog handler"),
            ("http", "token.is_some_and(|token| !authorized(head, token, web_host_cookie_auth))", "handler"),
            ("page", 'id="fwLoopEditForm"', "mounted loop editor"),
            ("web", 'apiJsonLive("/v1/loops/catalog")', "catalog and edit calls"),
            ("web", 'body: JSON.stringify({\n            id: loopId,', "catalog and edit calls"),
            ("web", "addCustomLoopBtn.addEventListener", "custom loop creation"),
            ("schedule_dispatch", "service.store().create(input, now_ms)", "custom loop creation"),
            ("web", "category: toDaemonScheduleCategory(opts.category)", "custom loop creation"),
            (runtime, ".with_schedules(schedule_access.clone())", "scheduler attachment"),
            ("http", "self.modular_choices = Some(ModularChoicesStore::new(&daemon_dir))", "scheduler attachment"),
            (runtime, "SchedulerWorker::spawn(", "scheduler attachment"),
            ("schedules/service/worker", ".with_modular_choices(", "scheduler attachment"),
            ("schedules/service/worker", "worker_service.tick(", "scheduler attachment"),
            (service, "            dispatcher,", "scheduler attachment"),
            (service, "!entry.opted_in || ", "due collection"),
            (service, "self.collect_due_catalog_loops(", "due collection"),
            (service, "runs.extend(loop_runs)", "due collection"),
            (service, "self.dispatch_runs(runs,", "due collection"),
            ("schedule_output", "self.dispatcher.dispatch(run)", "executing prompt dispatcher"),
            (runtime, "PromptExecutorScheduleDispatcher::for_harness", "executing prompt dispatcher"),
            ("schedule_runner", "self.executor.execute(&req)", "executing prompt dispatcher"),
        ):
            with self.subTest(remove=remove):
                replacement = "RecordOnlyDispatcher" if file == runtime else ""
                if remove == "AUDITOR_PROMPT.to_owned()":
                    replacement = "POLYMATH_PROMPT.to_owned()"
                result, reasons = self.classify("Curated loops", [*ready, (file, remove, replacement)])
                self.assertNotEqual(result[name], reality.LIVE)
                self.assertIn(reason, reasons[name])
                if "AUDITOR" in remove:
                    self.assertEqual(result[peer], reality.LIVE)
