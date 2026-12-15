"""Contract tests for the checked-in source map."""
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
MAP = ROOT / "docs/ARCHITECTURE_MAP.md"


def generate(*args):
    return subprocess.run(
        [sys.executable, "-I", "-B", "-X", "utf8", "tools/generate_architecture_map.py", *args],
        cwd=ROOT, capture_output=True, encoding="utf-8", timeout=60)


class ArchitectureMapTests(unittest.TestCase):
    def test_checked_in(self):
        result = generate("--check")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_determinism_and_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "mirror.md"
            for _ in range(2):
                result = generate("--out", path)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(path.read_bytes(), MAP.read_bytes())
                path.write_bytes(b"stale\n")
            result = generate("--check", "--strict", "--out", path)
            self.assertEqual(result.returncode, 1)
            self.assertIn("line 1", result.stderr)
            self.assertEqual(path.read_bytes(), b"stale\n")

    def test_sections_and_graph(self):
        doc = MAP.read_text(encoding="utf-8")
        for heading in ("System Topology Diagram", "Rust Workspace Crates & Binaries",
                        "Daemon HTTP / WebSocket API Surface", "CLI & MCP Surface",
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
        for item in ("/v1/prompt", "/v1/health", "/v1/rag/sync", "schedule_task",
                     "lesson_verify", "fleet-watch", "Reply defaults", "__fw"):
            self.assertIn(item, doc)

    def test_script_positions(self):
        lines = (ROOT / "web/index.html").read_text(encoding="utf-8").splitlines()
        rows = re.findall(r"(?m)^\| ([\w-]+) \| (\d+)–(\d+) \|", MAP.read_text(encoding="utf-8"))
        self.assertEqual(len(rows), sum('<script id="' in line for line in lines))
        for name, start, end in rows:
            self.assertIn(f'id="{name}"', lines[int(start) - 1])
            self.assertIn("</script>", lines[int(end) - 1])

    def test_dashboard_assets(self):
        page = (ROOT / "web/index.html").read_text(encoding="utf-8")
        doc = MAP.read_text(encoding="utf-8").split("### Dashboard assets in document order")[1]
        linked = re.findall(r'<script[^>]+src="/?(assets/[^"]+)"', page)
        self.assertEqual(re.findall(r'`(assets/[^`]+)`', doc.split("### Named scripts")[0]), linked)
        self.assertIn("__fwRefreshModelSheet", doc)

    def test_privacy(self):
        self.assertEqual(list(findings(MAP.read_bytes(), b"docs/ARCHITECTURE_MAP.md")), [])
