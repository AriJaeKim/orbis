"""Contract tests for the generated Orbis feature catalog."""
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


def generate(*args):
    return subprocess.run(
        [sys.executable, "-I", "-B", "-X", "utf8", "tools/generate_feature_catalog.py", *args],
        cwd=ROOT, capture_output=True, encoding="utf-8", timeout=60)


class FeatureCatalogTests(unittest.TestCase):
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
