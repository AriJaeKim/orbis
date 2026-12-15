"""Verify the generated OpenAPI bytes and static daemon method/path dispatch."""
import json
from pathlib import Path
import re
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools.feature_reality import DAEMON, ROUTE, rust
finally:
    sys.path.pop(0)

COMMAND = ["cargo", "run", "--locked", "--quiet", "--manifest-path", "rust/Cargo.toml",
           "-p", "fw-contract", "--example", "openapi"]


def dispatched_operations(http, constants):
    """Follow static resource arms into method_allowed. Unknown arm shapes fail closed."""
    dispatch = http.split("fn resource(", 1)[1].split("\n}", 1)[0]
    allowed = http.split("fn method_allowed(", 1)[1].split("\n}", 1)[0]
    methods = {}
    arm = (r"((?:Resource::\w+(?:\([^)]*\))?\s*\|\s*)*Resource::\w+(?:\([^)]*\))?)"
           r'\s*=>\s*\{?\s*(matches!\(method,[^)]*\)|method == "[A-Z]+")')
    for variants, expression in re.findall(arm, allowed):
        for variant in re.findall(r"Resource::(\w+)", variants):
            methods[variant] = re.findall(r'"([A-Z]+)"', expression)

    operations = set()
    key = r'(?:"/[^"]+"|[\w:]+)'
    pattern = rf"(?m)^[ \t]+({key}(?:\s*\|\s*{key})*)\s*=>\s*\{{?\s*Some\(Resource::(\w+)\)"
    for alternatives, variant in re.findall(pattern, dispatch):
        for name in re.split(r"\s*\|\s*", alternatives):
            path = name.strip('"') if name.startswith('"') else constants.get(name.split("::")[-1])
            if path:
                operations.update((method, path) for method in methods.get(variant, ()))
    return operations


class ContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.generated = subprocess.check_output([*COMMAND, "--", "--stdout"], cwd=ROOT)
        cls.paths = json.loads(cls.generated)["paths"]

    def test_committed_bytes(self):
        self.assertEqual((ROOT / "docs/openapi.v1.json").read_bytes(), self.generated,
                         "Regenerate with " + " ".join(COMMAND))

    def test_operation_metadata(self):
        for path, operations in self.paths.items():
            for verb, operation in operations.items():
                with self.subTest(path=path, verb=verb):
                    self.assertIn(operation["x-audience"], {"Ui", "Operator", "Internal"})
                    self.assertEqual(operation["security"], [] if path == "/v1/health" else [{"bearerAuth": []}])
                    self.assertTrue(operation["summary"])
                    self.assertTrue(operation["responses"])

    def test_operations_are_dispatched(self):
        sources = {file.name: rust(file) for file in DAEMON.glob("*.rs")}
        constants = dict(re.findall(r'const (\w+):\s*&str\s*=\s*"(' + ROUTE + ')"', "\n".join(sources.values())))
        actual = dispatched_operations(sources["http.rs"], constants)
        expected = {(verb.upper(), path) for path, operations in self.paths.items() for verb in operations}
        self.assertFalse(expected - actual, f"Missing daemon operations: {sorted(expected - actual)}")

    def test_only_dispatched_methods_count(self):
        source = """
fn resource(path: &str) {
        LIVE_PATH | "/api/live" => Some(Resource::Live),
        "/v1/removed" => None,
}
fn method_allowed(res: Resource, method: &str) {
        Resource::Live => matches!(method, "GET" | "HEAD"),
        Resource::Other => method == "POST",
}
"""
        operations = dispatched_operations(source, {"LIVE_PATH": "/v1/live", "UNUSED": "/v1/unused"})
        self.assertIn(("GET", "/v1/live"), operations)
        self.assertNotIn(("POST", "/v1/live"), operations)
        self.assertNotIn(("GET", "/v1/removed"), operations)
        self.assertNotIn(("GET", "/v1/unused"), operations)
