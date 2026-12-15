"""Verify the generated OpenAPI bytes and static daemon method/path dispatch."""
import json
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools.feature_reality import DAEMON, ROUTE, rust
finally:
    sys.path.pop(0)

COMMAND = ["cargo", "run", "--locked", "--quiet", "--manifest-path", "rust/Cargo.toml",
           "-p", "fw-contract", "--example", "openapi"]


def route_constants(root, http):
    """Index file modules by Rust path and bind names visible in http.rs."""
    constants = {}
    token_re = re.compile(
        r'\bconst\s+(\w+):\s*&str\s*=\s*"(' + ROUTE + r')"'
        r'|\bmod\s+(\w+)\s*\{'
        r'|r(?P<raw_hashes>#*)"[\s\S]*?"(?P=raw_hashes)'
        r'|"(?:\\.|[^"\\])*"'
        r"|'(?:\\.|[^'\\])'"
        r'|(\{)|(\})'
    )
    for file in root.rglob("*.rs"):
        module = file.relative_to(root).with_suffix("").parts
        if module[-1] in {"mod", "lib", "main"}:
            module = module[:-1]
        source = http if file == root / "http.rs" else rust(file)
        depth = 0
        inline_mods = []
        for match in token_re.finditer(source):
            name, path, mod_name, _raw_hashes, open_brace, close_brace = match.groups()
            if name is not None:
                qualified = "::".join(("crate", *module, *(m for m, _ in inline_mods), name))
                if constants.setdefault(qualified, path) != path:
                    raise ValueError(f"Ambiguous route constant {qualified}")
            elif mod_name is not None:
                depth += 1
                inline_mods.append((mod_name, depth))
            elif open_brace is not None:
                depth += 1
            elif close_brace is not None:
                if inline_mods and inline_mods[-1][1] == depth:
                    inline_mods.pop()
                depth = max(0, depth - 1)

    # Follow direct and grouped crate imports, including nested groups and aliases.
    for group in re.findall(r"(?m)^use crate::([^;]+);", http):
        scope = ["crate"]
        for token in re.findall(r"[\w:]+::\{|\}|[\w:]+(?:\s+as\s+\w+)?", group):
            if token.endswith("::{"):
                scope.append(token[:-3])
            elif token == "}":
                scope.pop()
            else:
                name, _, alias = " ".join(token.split()).partition(" as ")
                qualified = "::".join((*scope, name))
                if qualified in constants:
                    constants[alias or name.split("::")[-1]] = constants[qualified]
    return constants


def dispatched_operations(http, constants):
    """Follow static resource arms into method_allowed. Unknown arm shapes fail closed."""
    dispatch = http.split("fn resource(", 1)[1].split("\n}", 1)[0]
    allowed = http.split("fn method_allowed(", 1)[1].split("\n}", 1)[0]
    methods = {}
    body = allowed.split("{", 1)[1]
    if "match " in body:
        body = body.split("match ", 1)[1].split("{", 1)[1]
    arm_re = re.compile(
        r"((?:Resource::\w+(?:\([^)]*\))?\s*\|\s*)*Resource::\w+(?:\([^)]*\))?)"
        r'\s*=>\s*(?:\{\s*)?(matches!\(method,\s*"[A-Z]+"(?:\s*\|\s*"[A-Z]+")*\s*\)|method == "[A-Z]+")'
        r"\s*(?:\}\s*)?$"
    )
    # Split only top-level match arms (depth 0) so nested match/if expressions fail closed.
    arm_chunks, buf, depth = [], [], 0
    for i, ch in enumerate(body):
        if ch in "{([":
            depth += 1
            buf.append(ch)
        elif ch in "})]":
            if depth == 0:
                break
            depth -= 1
            buf.append(ch)
            if ch == "}" and depth == 0 and "=>" in "".join(buf):
                rest = body[i + 1:].lstrip()
                if rest.startswith("Resource::") or rest.startswith("_") or rest.startswith("}"):
                    arm_chunks.append("".join(buf).strip())
                    buf = []
        elif ch == "," and depth == 0:
            arm_chunks.append("".join(buf).strip())
            buf = []
        else:
            buf.append(ch)
    if "".join(buf).strip():
        arm_chunks.append("".join(buf).strip())
    for chunk in arm_chunks:
        matched = arm_re.fullmatch(chunk)
        if not matched:
            continue
        variants, expression = matched.groups()
        for variant in re.findall(r"Resource::(\w+)", variants):
            methods[variant] = re.findall(r'"([A-Z]+)"', expression)

    operations = set()
    key = r'(?:"/[^"]+"|[\w:]+)'
    pattern = rf"(?m)^[ \t]+({key}(?:\s*\|\s*{key})*)\s*=>\s*\{{?\s*Some\(Resource::(\w+)\)"
    for alternatives, variant in re.findall(pattern, dispatch):
        for name in re.split(r"\s*\|\s*", alternatives):
            if name.startswith('"'):
                path = name.strip('"')
            elif name.startswith("crate::"):
                path = constants.get(name)
            else:
                path = constants.get(name) or constants.get("crate::http::" + name.removeprefix("self::"))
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

    def test_preserve_order_feature_does_not_change_bytes(self):
        generated = subprocess.check_output(
            [*COMMAND, "--features", "serde_json/preserve_order", "--", "--stdout"], cwd=ROOT)
        self.assertEqual(self.generated, generated)

    def test_operation_metadata(self):
        for path, operations in self.paths.items():
            for verb, operation in operations.items():
                with self.subTest(path=path, verb=verb):
                    self.assertIn(operation["x-audience"], {"Ui", "Operator", "Internal"})
                    self.assertEqual(operation["security"], [] if path == "/v1/health" else [{"bearerAuth": []}])
                    self.assertTrue(operation["summary"])
                    self.assertTrue(operation["responses"])

    def test_operations_are_dispatched(self):
        http = rust(DAEMON / "http.rs")
        actual = dispatched_operations(http, route_constants(DAEMON, http))
        expected = {(verb.upper(), path) for path, operations in self.paths.items() for verb in operations}
        self.assertFalse(expected - actual, f"Missing daemon operations: {sorted(expected - actual)}")

    def test_nested_module_constants_are_scoped(self):
        http = """
use crate::{first::routes::{PATH as FIRST}, second::routes::PATH};
fn resource(path: &str) {
        FIRST | PATH | crate::third::routes::PATH => Some(Resource::Live),
        crate::missing::PATH => Some(Resource::Other),
}
fn method_allowed(res: Resource, method: &str) {
        Resource::Live => method == "GET",
        Resource::Other => method == "POST",
}
"""
        with TemporaryDirectory() as folder:
            root = Path(folder)
            for module in ("first", "second", "third"):
                file = root / module / ("routes/mod.rs" if module == "third" else "routes.rs")
                file.parent.mkdir(parents=True)
                file.write_text(f'pub const PATH: &str = "/v1/{module}";', encoding="utf-8")
            self.assertEqual(dispatched_operations(http, route_constants(root, http)),
                             {("GET", "/v1/first"), ("GET", "/v1/second"), ("GET", "/v1/third")})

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

    def test_inline_module_constants_are_scoped(self):
        http = """
use crate::routes::PATH;
fn resource(path: &str) {
        PATH => Some(Resource::Live),
}
fn method_allowed(res: Resource, method: &str) {
        Resource::Live => method == "GET",
}
"""
        with TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "routes.rs").write_text(
                'pub const PATH: &str = "/v1/other";\n'
                "mod nested { const B: char = '}'; const R: &str = r#\"a \" } \" b\"#; pub const PATH: &str = \"/v1/ready\"; }\n",
                encoding="utf-8",
            )
            self.assertEqual(dispatched_operations(http, route_constants(root, http)), {("GET", "/v1/other")})

    def test_compound_method_guard_fails_closed(self):
        source = """
fn resource(path: &str) {
        "/v1/toggles" => Some(Resource::Toggles),
        "/v1/nested" => Some(Resource::Nested),
}
fn method_allowed(res: Resource, method: &str) {
        match res {
            Resource::Toggles => matches!(method, "GET" | "PATCH") && method != "PATCH",
            Resource::Nested => match res { Resource::Nested => method == "PATCH", _ => false } && method != "PATCH",
        }
}
"""
        self.assertEqual(dispatched_operations(source, {}), set())
