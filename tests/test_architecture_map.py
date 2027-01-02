"""Contract tests for the checked-in source map."""
import io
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
MAP = ROOT / "docs/ARCHITECTURE_MAP.md"
sys.path.insert(0, str(ROOT))
try:
    from tools import atlas_inventory, daemon_routes, generate_architecture_map as atlas, generate_feature_catalog
finally:
    sys.path.pop(0)


def generate(*args):
    return subprocess.run(
        [sys.executable, "-I", "-B", "-X", "utf8", "tools/generate_architecture_map.py", *args],
        cwd=ROOT, capture_output=True, encoding="utf-8", timeout=60)


class ArchitectureMapTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.document = atlas.render()

    def test_checked_in_public_copy(self):
        self.assertTrue(MAP.is_file())
        self.assertEqual(list(findings(MAP.read_bytes(), b"docs/ARCHITECTURE_MAP.md")), [])

    def test_determinism_and_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "mirror.md"
            for _ in range(2):
                result = generate("--out", path)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(path.read_bytes(), self.document.encode("utf-8"))
                path.write_bytes(b"stale\n")
            result = generate("--check", "--strict", "--out", path)
            self.assertEqual(result.returncode, 1)
            self.assertIn("line 1", result.stderr)
            self.assertEqual(path.read_bytes(), b"stale\n")

    def test_sections_and_graph(self):
        doc = self.document
        for heading in ("System Topology Diagram", "Rust Workspace Crates & Binaries",
                        "Daemon HTTP API Surface", "CLI & MCP Surface",
                        "Web UI Architecture", "Desktop (Tauri) & Android/Mobile Shells",
                        "RAG & Storage Architecture", "Test Suites & CI Verification Gates",
                        "How Continuous Updates Work"):
            self.assertIn("## " + heading + "\n", doc)
        graph = doc.split('```mermaid\nflowchart TD\n')[1].split('\n```')[0]
        defined = set()
        for edge in graph.splitlines():
            left, right = edge.strip().split(" --> ")
            for node in (left, right):
                match = re.fullmatch(r'([A-Za-z]+)(?:\["([^"\n]+)"\])?', node)
                self.assertIsNotNone(match, node)
                if match[2]:
                    defined.add(match[1])
                self.assertIn(match[1], defined)
        self.assertTrue({"Daemon", "Clients", "Providers", "RAG", "Bridge"} <= defined)
        for item in ("/v1/prompt", "/v1/prompt/trace", "/v1/health", "/v1/rag/sync", "schedule_task",
                     "lesson_verify", "fleet-watch", "fw-hook-shim", "fw-golden", "panel_ipc.rs",
                     "store_registry.rs", "Reply defaults", "__fw"):
            self.assertIn(item, doc)

    def test_nested_mounts_and_helper_aliases(self):
        source = """
        fn router() -> Router {
            Router::new().nest("/v1", api()).nest("/api", api())
        }
        fn api() -> Router {
            Router::new().nest("/things", Router::new()
                .route("/{id}", get(read).patch(update))
                .merge(actions()))
        }
        fn actions() -> Router { Router::new().route("/{id}/close", post(close)) }
        fn unused() -> Router { Router::new().route("/unused", get(noop)) }
        """
        self.assertEqual(daemon_routes.operations(ROOT, source), {
            (verb, prefix + "/things/{id}" + action)
            for prefix in ["/v1", "/api"]
            for verb, action in [("GET", ""), ("PATCH", ""), ("POST", "/close")]
        })

    def test_item_suffixes_stay_with_their_prefix(self):
        lookup = """
            if let Some(rest) = path.strip_prefix(ITEM_PREFIX) {
                if let Some(id) = rest.strip_suffix(ACTION_SUFFIX) {
                    return single(id).then_some(Resource::Update(id));
                }
                return single(rest).then_some(Resource::Item(rest));
            }
            if let Some(name) = path.strip_prefix("/api/other/") {
                return Some(Resource::Other(name));
            }
        """
        result = daemon_routes.item_operations(lookup, {"ITEM_PREFIX": "/v1/sample/", "ACTION_SUFFIX": "/update"},
                                                {"Item": ["GET"], "Update": ["POST"], "Other": ["DELETE"]})
        self.assertEqual(set(result), {("GET", "/v1/sample/{id}"), ("POST", "/v1/sample/{id}/update"),
                                       ("DELETE", "/api/other/{id}")})

    def test_daemon_inventory_includes_mounted_handlers_and_contract(self):
        ops = atlas.route_operations()
        expected = {
            ("POST", "/v1/connectors/{id}/test"), ("PUT", "/v1/hooks/pretool-rules"),
            ("POST", "/v1/experiments/{id}/record-epoch"), ("PATCH", "/v1/models/drift/config"),
            ("POST", "/v1/review-process/commit"), ("POST", "/v1/review-process/reveal"),
            ("GET", "/v1/review-process/receipts/{id}"),
            ("DELETE", "/v1/review-process/profiles/{id}"), ("POST", "/v1/cores/{id}/duplicate"),
            ("GET", "/v1/schedules/{id}/runs/{run}/artifact"), ("POST", "/v1/threads/import-handoff"),
            ("POST", "/v1/integrations/t3/threads/{id}/send"),
        }
        contract = json.loads(atlas.read(ROOT / "docs/openapi.v1.json"))["paths"]
        expected.update((verb.upper(), path) for path, verbs in contract.items() for verb in verbs)
        self.assertFalse(expected - ops, sorted(expected - ops))
        self.assertNotIn(("GET", "/v1/cores/{id}"), ops)
        self.assertFalse(any(p.startswith("/api/") for _, p in ops))
        self.assertFalse(any(m == "HEAD" or p.endswith("/") for m, p in ops))
        groups = atlas.route_groups(ops)
        counts = f"{len(groups)} API families / {sum(map(len, groups.values()))} paths / {len(ops)} operations"
        self.assertIn(counts, atlas.read(ROOT / "README.md"))
        self.assertIn(counts, self.document)
        catalog = generate_feature_catalog.render()
        self.assertIn(f"| API operations (excluding HEAD) | {len(ops)} |", catalog)
        self.assertIn(f"| API route families | {len(groups)} |", catalog)

    def test_named_scripts_and_low_churn_format(self):
        page = atlas.read(ROOT / "web/index.html")
        expected_ids = re.findall(r'<script\b[^>]*\bid="([\w-]+)"', page)
        doc = MAP.read_text(encoding="utf-8")
        named = doc.split("### Named scripts\n")[1].split("\n### Scripts loaded on demand")[0]
        rows = re.findall(r"(?m)^\| ([A-Za-z][\w-]*) \| ([^|]+) \|$", named)
        self.assertEqual([name for name, _ in rows], expected_ids)
        # Ensure volatile line numbers, line ranges, crate line counts, and test-file counts are absent.
        self.assertNotIn("Inclusive lines", doc)
        self.assertNotIn("First line", doc)
        self.assertNotIn("largest sources (lines)", doc)
        self.assertNotRegex(doc, r"`[a-z_]+\.rs \(\d+\)`")
        self.assertNotRegex(doc, r"`(?:chats|project|constellation|monitor|fleet) L\d+`")
        self.assertNotRegex(doc, r"\b\d+ files matching `")

    def test_rust_and_html_line_shift_zero_diff_invariant(self):
        baseline = MAP.read_bytes()
        rust_targets = {
            (ROOT / rel).resolve()
            for rel in (
                "rust/crates/fw-daemon/src/main.rs",
                "rust/crates/fw-cli/src/lib.rs",
                "rust/crates/fw-daemon/src/http.rs",
                "rust/crates/fw-daemon/src/store_registry.rs",
            )
        }
        html_target = (ROOT / "web/index.html").resolve()
        html_targets = {html_target, *(ROOT / "web/partials").resolve().glob("*.html")}
        orig_read_text = Path.read_text
        shifted_files = set()

        def shifted_read_text(path_obj, *args, **kwargs):
            text = orig_read_text(path_obj, *args, **kwargs)
            if path_obj in rust_targets:
                shifted_files.add(path_obj)
                return ("// volatile comment line\n" * 500) + text
            if path_obj.resolve() in html_targets:
                # Pad inside fold cards too, between the summary and its first label.
                padding = "\n<!-- volatile comment line -->\n" * 5
                shifted_files.add(path_obj.resolve())
                return padding + text.replace("</summary>", "</summary>" + padding)
            return text

        with mock.patch.object(Path, "read_text", autospec=True, side_effect=shifted_read_text):
            shifted = atlas.render().encode("utf-8")
        self.assertEqual(shifted_files, rust_targets | html_targets)
        self.assertEqual(shifted, baseline, "Inserting comment lines must produce a 0-byte diff in ARCHITECTURE_MAP.md")

    def test_gitattributes_marks_generated_monolithic_docs(self):
        attrs = (ROOT / ".gitattributes").read_text(encoding="utf-8")
        self.assertIn("docs/ARCHITECTURE_MAP.md linguist-generated=true", attrs)
        self.assertIn("docs/FEATURE_CATALOG.md linguist-generated=true", attrs)

    def test_dashboard_assets(self):
        page = atlas.read(ROOT / "web/index.html")
        doc = self.document.split("### Dashboard assets in document order")[1]
        linked = re.findall(r'<script[^>]+src="/?(assets/[^"]+)"', page)
        self.assertEqual(re.findall(r'`(assets/[^`]+)`', doc.split("### Named scripts")[0]), linked)
        self.assertIn("__fwRefreshModelSheet", doc)

    def test_panel_routes_counts_literals_and_constants(self):
        total, _, panel_routes = atlas_inventory.tauri_ipc_summary(ROOT, atlas.production)
        self.assertEqual(panel_routes, 91)  # Includes GET, POST and conditional DELETE for local ESTOP.
        self.assertIn(f"`daemon_panel_request`, {panel_routes} allowlisted `PANEL_ROUTES`", atlas.read(MAP))
        self.assertGreater(total, 0)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            src = root / "desktop/src-tauri/src"
            src.mkdir(parents=True)
            (src / "panel_ipc.rs").write_text("""
                const ROUTE_A: &str = "/v1/a";
                pub const PANEL_ROUTES: &[(&str, &str, bool)] = &[
                    ("GET", "/v1/literal", true),
                    ("POST", ROUTE_A, false),
                    ("PATCH", monitoring::WATCH, true),
                    // ("DELETE", "/v1/commented", true),
                ];
                fn unrelated() { let _ = ("GET", "/v1/outside", true); }
                #[cfg(test)]
                mod tests { const EXTRA: (&str, &str, bool) = ("GET", "/v1/test", true); }
            """, encoding="utf-8")
            _, _, count = atlas_inventory.tauri_ipc_summary(root, atlas.production)
            self.assertEqual(count, 3)

    def test_fragments_exist_and_assemble_deterministically(self):
        frags_dir = ROOT / "docs/fragments/architecture_map"
        expected = [
            "01-topology.md", "02-workspace.md", "03-http-api.md",
            "04-cli-mcp.md", "05-web-ui.md", "06-desktop-mobile.md",
            "07-rag-storage.md", "08-test-suites.md", "09-continuous-updates.md",
        ]
        for name in expected:
            path = frags_dir / name
            self.assertTrue(path.is_file(), f"Missing fragment {path}")
            raw = path.read_bytes()
            self.assertNotIn(b"\r\n", raw, f"Fragment must use LF line endings: {name}")
            self.assertEqual(list(findings(raw, f"docs/fragments/architecture_map/{name}".encode("utf-8"))), [])
        for rel in ("static/03-typed-v1-payloads.md", "static/07-rag-notes.md"):
            path = frags_dir / rel
            self.assertTrue(path.is_file(), f"Missing static sub-fragment {path}")
            self.assertNotIn(b"\r\n", path.read_bytes())
        assembled = atlas.assemble_map(atlas.section_fragments()).encode("utf-8")
        self.assertEqual(assembled, MAP.read_bytes())

    def test_fragment_drift_and_mirror_isolation(self):
        with tempfile.TemporaryDirectory() as directory:
            tmp = Path(directory)
            frags = tmp / "frags"
            out = tmp / "ARCHITECTURE_MAP.md"
            res = generate("--out", out, "--fragments-dir", frags)
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(out.read_bytes(), MAP.read_bytes())
            res = generate("--check", "--out", out, "--fragments-dir", frags)
            self.assertEqual(res.returncode, 0, res.stderr)
            # Drift in a single generated fragment is caught by --check.
            target = frags / "04-cli-mcp.md"
            target.write_bytes(b"drifted\n")
            res = generate("--check", "--out", out, "--fragments-dir", frags)
            self.assertEqual(res.returncode, 1)
            self.assertIn("fragment drift", res.stderr)
            # Missing generated fragment is caught by --check.
            target.unlink()
            res = generate("--check", "--out", out, "--fragments-dir", frags)
            self.assertEqual(res.returncode, 1)
            self.assertIn("fragment missing", res.stderr)
            # Mirror mode (--out only) writes exact map bytes without touching fragments.
            mirror_dir = tmp / "mirror"
            mirror = mirror_dir / "ARCHITECTURE_MAP.md"
            res = generate("--out", mirror)
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(mirror.read_bytes(), MAP.read_bytes())
            self.assertEqual(list(mirror_dir.iterdir()), [mirror])

    def test_out_never_replaces_canonical_authored_sources(self):
        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.object(atlas.atlas_output, "publish") as publish, \
                mock.patch.object(atlas, "render", return_value="map"), \
                mock.patch.object(atlas, "section_fragments", return_value=[]):
            for name in atlas.AUTHORED:
                source = atlas.FRAGMENTS_DIR / name
                for extra in ([], ["--fragments-dir", directory],
                              ["--fragments-dir", str(atlas.FRAGMENTS_DIR)]):
                    argv = ["atlas", "--out", str(source), *extra]
                    with self.subTest(argv=argv), mock.patch.object(sys, "argv", argv), \
                            mock.patch.object(sys, "stderr", new_callable=io.StringIO) as stderr:
                        self.assertEqual(atlas.main(), 1)
                        self.assertIn("separate from its fragments", stderr.getvalue())
                        publish.assert_not_called()

    def test_custom_fragments_require_explicit_map_output(self):
        with tempfile.TemporaryDirectory() as directory:
            result = generate("--check", "--fragments-dir", directory)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertIn("requires --out", result.stderr)
            self.assertEqual(list(Path(directory).iterdir()), [])
        result = generate("--check", "--fragments-dir", atlas.FRAGMENTS_DIR.relative_to(ROOT))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_complete_custom_sources_include_both_embedded_sections(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "static").mkdir()
            for name in atlas.AUTHORED:
                (root / name).write_text(f"override {name}\n", encoding="utf-8")
            out = root / "map.md"
            result = generate("--out", out, "--fragments-dir", root)
            self.assertEqual(result.returncode, 0, result.stderr)
            body = out.read_text(encoding="utf-8")
            for name in atlas.AUTHORED:
                self.assertEqual(body.count(f"override {name}"), 1)
            for name, target in zip(atlas.EMBEDDED_FRAGMENTS, ("03-http-api.md", "07-rag-storage.md")):
                self.assertIn(f"override {name}", (root / target).read_text(encoding="utf-8"))
            result = generate("--check", "--out", out, "--fragments-dir", root)
            self.assertEqual(result.returncode, 0, result.stderr)

    def test_incomplete_custom_sources_leave_all_outputs_untouched(self):
        for names in (atlas.STATIC_FRAGMENTS, atlas.EMBEDDED_FRAGMENTS, atlas.AUTHORED[1:]):
            with self.subTest(names=names), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / "static").mkdir()
                for name in (*names, "map.md", "02-workspace.md"):
                    (root / name).write_bytes(b"original")
                before = {p: p.read_bytes() for p in root.rglob("*.md")}
                result = generate("--out", root / "map.md", "--fragments-dir", root)
                self.assertEqual(result.returncode, 1)
                self.assertIn("Incomplete architecture map sources", result.stderr)
                self.assertEqual(before, {p: p.read_bytes() for p in root.rglob("*.md")})

    def test_interrupted_publication_restores_previous_batch_and_cleans_staging(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            old, new, out = (root / name for name in ("old.md", "new.md", "map.md"))
            old.write_bytes(b"original")
            out.write_bytes(b"previous")
            replace = atlas.atlas_output.os.replace

            def interrupt(source, destination):
                self.assertEqual(Path(source).parent, destination.parent)
                if destination == out:
                    self.assertEqual(old.read_bytes(), b"changed")
                    self.assertTrue(new.is_file())
                    raise KeyboardInterrupt
                replace(source, destination)

            with mock.patch.object(atlas.atlas_output.os, "replace", side_effect=interrupt):
                with self.assertRaises(KeyboardInterrupt):
                    atlas.atlas_output.publish({old: b"changed", new: b"created", out: b"map"})
            self.assertEqual({p: p.read_bytes() for p in root.iterdir()}, {old: b"original", out: b"previous"})

    def test_second_writer_waits_for_publication_lock(self):
        script = ("from tools.atlas_output import output_lock\n"
                  "print('ready', flush=True)\n"
                  "with output_lock(): print('acquired', flush=True)")
        with atlas.atlas_output.output_lock():
            child = subprocess.Popen([sys.executable, "-B", "-c", script], cwd=ROOT,
                                     stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            self.addCleanup(child.kill)
            self.assertEqual(child.stdout.readline().strip(), "ready")
            with self.assertRaises(subprocess.TimeoutExpired):
                child.wait(timeout=0.25)
        stdout, stderr = child.communicate(timeout=15)
        self.assertEqual(child.returncode, 0, stderr)
        self.assertEqual(stdout.strip(), "acquired")

    def test_zero_conflict_structure_invariants(self):
        doc = MAP.read_text(encoding="utf-8")
        # Volatile counts removed from workspace, settings, stores, and hook-shim.
        self.assertNotIn("| Module files |", doc)
        self.assertNotRegex(doc, r"\*\*\d+ settings groups\*\*")
        self.assertNotRegex(doc, r"\(\d+ active entries\)")
        self.assertNotRegex(doc, r"`--module` \(\d+\):")
        # One asset and one global contract per bullet line (no packed multi-item rows).
        assets_block = doc.split("### Dashboard assets in document order\n")[1].split("\n### Named scripts")[0].strip()
        asset_lines = [line for line in assets_block.splitlines() if line.strip()]
        self.assertGreater(len(asset_lines), 10)
        for line in asset_lines:
            self.assertRegex(line, r"^- `assets/[^`]+`$")
        contracts_block = doc.split("### Global contracts\n")[1].split("\n## Desktop")[0].strip()
        contract_lines = [line for line in contracts_block.splitlines() if line.startswith("- ")]
        self.assertGreater(len(contract_lines), 50)
        for line in contract_lines:
            self.assertRegex(line, r"^- `__fw\w+`$")
        # Storage table rows are deterministically sorted by path.
        rag_section = doc.split("## RAG & Storage Architecture\n")[1].split("\n## Test Suites")[0]
        store_paths = re.findall(r"(?m)^\| `([^`]+)` \| (?:state_dir|external) \|", rag_section)
        self.assertGreater(len(store_paths), 50)
        self.assertEqual(store_paths, sorted(store_paths))

    def test_privacy(self):
        self.assertEqual(list(findings(self.document.encode("utf-8"), b"docs/ARCHITECTURE_MAP.md")), [])
