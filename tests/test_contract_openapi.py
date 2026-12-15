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
    from tools.feature_reality import DAEMON, ROUTE, routing_source, rust
    from tools.generate_architecture_map import route_groups, webhook_formats
finally:
    sys.path.pop(0)

COMMAND = ["cargo", "run", "--locked", "--quiet", "--manifest-path", "rust/Cargo.toml",
           "-p", "fw-contract", "--example", "openapi"]


LOGOUT = "/v1/auth/logout"
SESSION_SCHEMES = {"sessionCookie": "fw_session", "stagingSessionCookie": "fw_session_staging"}


def route_constants(root, http):
    """Index file modules by Rust path and bind names visible in http.rs."""
    constants = {}
    token_re = re.compile(
        r'\bconst\s+(\w+):\s*&str\s*=\s*"(' + ROUTE + r'|/[a-z-]+)"'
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
    # A decision path requires exactly one nonempty segment between its collection and suffix.
    parameterized = (
        r"if let Some\(id\) = path.strip_prefix\(([\w:]+)\)"
        r"\s*.and_then\(\|s\| s.strip_prefix\('/'\)\).and_then\(\|s\| s.strip_suffix\(\"(/[a-z-]+)\"\)\)"
        r"\s*.filter\(\|s\| !s.is_empty\(\) && !s.contains\('/'\)\)\s*\{"
        r"\s*return Some\(Resource::(\w+)\(id\)\);"
    )
    for collection, suffix, variant in re.findall(parameterized, dispatch):
        if collection in constants:
            operations.update((method, constants[collection] + "/{id}" + suffix)
                              for method in methods.get(variant, ()))
    # Item routes with a shared prefix and named action suffixes.
    items = r"(?m)^( +)if let Some\(rest\) = path\.strip_prefix\((\w+)\) \{(.*?)^\1\}"
    action = (
        r"if let Some\(id\) = rest\.strip_suffix\((\w+)\) \{\s*"
        r"return \(!id\.is_empty\(\) && !id\.contains\('/'\)\)\s*"
        r"\.then_some\(Resource::(\w+)\(id\)\);"
    )
    for _, prefix, block in re.findall(items, dispatch, re.S):
        for suffix, variant in re.findall(action, block):
            if prefix in constants and suffix in constants:
                operations.update((method, constants[prefix] + "{id}" + constants[suffix])
                                  for method in methods.get(variant, ()))
    # Static equality branches in the fallback arm bypass the main match table.
    equality = r'path == "(' + ROUTE + r')"'
    fallback = (
        r'if (path == "' + ROUTE + r'"(?:\s*\|\|\s*path == "' + ROUTE + r'")*)'
        r'\s*\{\s*return Some\(Resource::(\w+)\);\s*\}'
    )
    for condition, variant in re.findall(fallback, dispatch):
        for path in re.findall(equality, condition):
            operations.update((method, path) for method in methods.get(variant, ()))
    return operations


def auth_operations(http, auth, constants):
    """Auth is dispatched before resource(). Require routing, preflight and a handler."""
    if not re.search(r"if auth::is_route\(head\.path\)\s*\{\s*return auth::respond\(", http):
        return set()
    def body(name):
        return auth.partition(f"fn {name}(")[2].partition("\n}")[0]

    routes = re.search(r"matches!\(path, ([\w |]+)\)", body("is_route"))
    rule = re.search(
        r'let expected = if matches!\(head.path, ([\w |]+)\) \{ "([A-Z]+)" \} '
        r'else \{ "([A-Z]+)" \};\s*if head.method != expected \{\s*return Err\(', body("preflight"))
    respond = body("respond")
    if not routes or not rule or "if let Err(e) = preflight(&head)" not in respond or "handle(&head," not in respond:
        return set()
    allowed = set(re.findall(r"\w+", routes[1]))
    first = set(re.findall(r"\w+", rule[1]))
    handlers = set(re.findall(r"(?m)^\s*(\w+) => \{", body("handle")))
    operations = set()
    for name, alias in re.findall(r"(AUTH_\w+) as (\w+)", auth):
        path = constants.get("crate::http::" + name)
        if path and alias in allowed & handlers:
            operations.add((rule[2] if alias in first else rule[3], path))
    return operations


class ContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.generated = subprocess.check_output([*COMMAND, "--", "--stdout"], cwd=ROOT)
        doc = json.loads(cls.generated)
        cls.schemas = doc["components"]["schemas"]
        cls.paths = doc["paths"]
        cls.schemes = doc["components"]["securitySchemes"]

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
                    security = [] if path in ("/v1/health", "/v1/auth/status", "/v1/auth/login") else [{"bearerAuth": []}]
                    if path == LOGOUT:
                        security = [{name: []} for name in SESSION_SCHEMES] + [{}]
                    self.assertEqual(operation["security"], security)
                    self.assertTrue(operation["summary"])
                    self.assertTrue(operation["responses"])

    def test_core_payload_references(self):
        # A regeneration must not silently drop a request, response or nested definition.
        reads = ("health", "ready", "status", "auth/status", "schedules", "loops/catalog",
                 "backlog", "delegates", "providers", "providers/auth", "toggles", "approvals")
        writes = ("auth/login", "schedules", "loops/toggle", "backlog", "delegates",
                  "toggles", "approvals/{id}/decide")
        methods = [("get", path) for path in reads] + [("post", path) for path in writes]
        for verb, path in [*methods, ("patch", "toggles"), ("post", "auth/logout")]:
            with self.subTest(verb=verb, path=path):
                operation = self.paths["/v1/" + path][verb]
                responses = operation["responses"]
                parts = [responses["2XX"], responses["default"]]
                if path == "ready":
                    self.assertEqual(responses["503"]["content"], responses["2XX"]["content"])
                if verb != "get" and path != "auth/logout":
                    self.assertTrue(operation["requestBody"]["required"])
                    parts.append(operation["requestBody"])
                for part in parts:
                    ref = part["content"]["application/json"]["schema"]["$ref"]
                    self.assertIn(ref.removeprefix("#/components/schemas/"), self.schemas)
        for ref in re.findall(r'"\$ref": "([^"]+)"', json.dumps(self.schemas)):
            self.assertIn(ref.removeprefix("#/components/schemas/"), self.schemas)

    def test_request_fields_follow_daemon_inputs(self):
        def definition(path, kind, name):
            source = rust(DAEMON / path)
            body = re.search(rf"(?ms)\b{kind} {name}\s*\{{(.*?)^}}", source)
            self.assertIsNotNone(body, name)
            return body[1]

        def fields(path, name):
            body = definition(path, "struct", name)
            return set(re.findall(r"(?m)^\s*(?:pub(?:\(\w+\))?\s+)?(\w+)\s*:", body))

        # The schedule HTTP wrapper flattens its inner request beside client_request_id.
        schedules = "schedules/types.rs"
        wrapper = fields(schedules, "CreateScheduleBody")
        wrapper.remove("schedule")
        for schema, expected in (
            ("TogglePatch", fields("toggles/state.rs", "TogglePatch")),
            ("EngineSettings", fields("toggles/state.rs", "EngineSettings")),
            ("ProviderSettings", fields("toggles/providers.rs", "ProviderTogglePatch")),
            ("CreateScheduleRequest", wrapper | fields(schedules, "CreateScheduleRequest")),
            ("DelegateRequest", fields("http/bodies.rs", "CreateDelegateBody")),
            ("LoopEdit", fields("modular_choices.rs", "LoopToggleRequest")),
        ):
            with self.subTest(schema=schema):
                self.assertEqual(set(self.schemas[schema]["properties"]), expected)

        commands = definition("modular_choices/api.rs", "enum", "LoopCommand")
        variants = re.findall(r"\w+\s*\{([^}]+)\}", commands)
        expected = [set(re.findall(r"(\w+)\s*:", variant)) for variant in variants]
        union = self.schemas["LoopRequest"]["anyOf"]
        self.assertIn({"$ref": "#/components/schemas/LoopEdit"}, union)
        self.assertEqual(len(union), len(expected) + 1)
        self.assertCountEqual([set(item["properties"]) for item in union if "properties" in item], expected)

        self.assertEqual(self.schemas["LoopEdit"]["minProperties"], 2)
        for item in union:
            for key, field in item.get("properties", {}).items():
                if key in ("run_now", "reset"):
                    self.assertIs(field["const"], True)

    def test_conditional_reads_have_bodyless_not_modified_responses(self):
        for resource in ("status", "providers", "delegates", "pacing", "capabilities",
                         "live", "threads", "rag/query"):
            responses = self.paths["/v1/" + resource]["get"]["responses"]
            self.assertNotIn("content", responses["304"])
            if resource in ("status", "providers", "delegates"):
                self.assertIn("content", responses["default"])
        self.assertNotIn("304", self.paths["/v1/threads"]["post"]["responses"])

    def test_operations_are_dispatched(self):
        http = routing_source()
        constants = route_constants(DAEMON, http)
        actual = dispatched_operations(http, constants)
        actual.update(auth_operations(http, rust(DAEMON / "http/auth.rs"), constants))
        expected = {(verb.upper(), path) for path, operations in self.paths.items() for verb in operations}
        self.assertFalse(expected - actual, f"Missing daemon operations: {sorted(expected - actual)}")

    def test_logout_uses_browser_session(self):
        self.assertEqual(set(self.paths[LOGOUT]), {"post"})
        for name, cookie in SESSION_SCHEMES.items():
            self.assertEqual(self.schemes[name], {"type": "apiKey", "in": "cookie", "name": cookie})

    def test_auth_dispatch_requires_all_three_stages(self):
        http = routing_source()
        auth = rust(DAEMON / "http/auth.rs")
        constants = {"crate::http::AUTH_LOGOUT": LOGOUT}
        self.assertEqual(auth_operations(http, auth, constants), {("POST", LOGOUT)})
        for old in ("LOGOUT | RESET", "preflight(&head)", "LOGOUT =>"):
            with self.subTest(old=old):
                self.assertFalse(auth_operations(http, auth.replace(old, "REMOVED"), constants))

    def test_inventory_includes_external_route_parsers(self):
        groups = route_groups()
        self.assertIn("/v1/cores", groups["/v1/(root)"])
        for family in ("/api", "/v1"):
            self.assertIn(family + "/hooks/", webhook_formats())
            self.assertNotIn(family + "/hooks/", groups.get(family + "/hooks", []))
        self.assertIn("/api/hooks/toggle", groups["/api/hooks"])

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
        _ => {
            if path == "/v1/fallback" || path == "/api/fallback" {
                return Some(Resource::Live);
            }
            if path == "/v1/conditional" && enabled {
                return Some(Resource::Other);
            }
        }
}
fn method_allowed(res: Resource, method: &str) {
        Resource::Live => matches!(method, "GET" | "HEAD"),
        Resource::Other => method == "POST",
}
"""
        operations = dispatched_operations(source, {"LIVE_PATH": "/v1/live", "UNUSED": "/v1/unused"})
        self.assertIn(("GET", "/v1/live"), operations)
        self.assertIn(("GET", "/v1/fallback"), operations)
        self.assertIn(("GET", "/api/fallback"), operations)
        self.assertNotIn(("POST", "/v1/conditional"), operations)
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
