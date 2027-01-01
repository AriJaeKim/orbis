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
    from tools.generate_v1_clients import method_name
    from tools.feature_reality import DAEMON, routing_source, rust
    from tools.daemon_routes import auth_operations, dispatched_operations, operations as daemon_operations, route_constants
    from tools.generate_architecture_map import route_groups, webhook_formats
finally:
    sys.path.pop(0)

COMMAND = ["cargo", "run", "--locked", "--quiet", "--manifest-path", "rust/Cargo.toml",
           "-p", "fw-contract", "--example", "openapi"]
if __package__:
    from .openapi_surface import APPROVALS, LOGOUT, MEDIA, OWNER_ONLY, SESSION_OR_BEARER, SESSION_SCHEMES, T3, THREAD_READ
else:
    from openapi_surface import APPROVALS, LOGOUT, MEDIA, OWNER_ONLY, SESSION_OR_BEARER, SESSION_SCHEMES, T3, THREAD_READ


class NestedRouteTests(unittest.TestCase):
    def test_expansion_requires_mounted_read_and_parser(self):
        http = routing_source()
        expansion = ("GET", T3 + "/threads/{id}/messages/{message_id}")
        actual = daemon_operations(DAEMON, http)
        self.assertIn(expansion, actual)
        self.assertNotIn(("POST", expansion[1]), actual)
        for token in ("crate::t3_chat::respond(", "Target::Thread(rest)", "Resource::T3Read(_) => matches!"):
            with self.subTest(token=token):
                self.assertIn(token, http)
                self.assertNotIn(expansion, daemon_operations(DAEMON, http.replace(token, "removed")))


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

    def test_doctor_reports_both_audit_chains(self):
        doctor = self.schemas["DoctorResponse"]
        self.assertIn("audit_chain", doctor["required"])
        self.assertEqual(doctor["properties"]["audit_chain"]["$ref"], "#/components/schemas/DoctorAuditChain")
        chain = self.schemas["DoctorAuditChain"]
        self.assertCountEqual(chain["required"], ["estop", "operator"])
        for field in chain["required"]:
            self.assertEqual(chain["properties"][field]["type"], "string")

    def test_token_efficiency_requires_unique_providers_and_returns_restore_point(self):
        providers = self.schemas["EfficiencyApply"]["properties"]["providers"]
        self.assertIs(providers["uniqueItems"], True)
        self.assertIn("pre_rollback_backup_id", self.schemas["EfficiencyRestored"]["required"])

    def test_hook_health_and_optional_repair_body(self):
        health = self.paths["/v1/hooks/health"]["get"]
        repair = self.paths["/v1/hooks/repair"]["post"]
        self.assertFalse(repair["requestBody"]["required"])
        for part, name in [(health["responses"]["2XX"], "HealthReport"),
                           (repair["requestBody"], "HookRepairRequest"),
                           (repair["responses"]["2XX"], "RepairReport")]:
            self.assertEqual(part["content"]["application/json"]["schema"]["$ref"],
                             "#/components/schemas/" + name)
        request = self.schemas["HookRepairRequest"]
        self.assertFalse(request["additionalProperties"])
        self.assertFalse(request["properties"]["apply"]["default"])
        self.assertIn("errors", self.schemas["RepairReport"]["required"])

    def test_owner_replies_are_typed_and_closed(self):
        for name in ("ApprovalRespondInput", "ApprovalCheckInput", "ApprovalSecretSubmit",
                     "ApprovalSecretCancel", "ApprovalCard", "ApprovalReceipt"):
            self.assertIs(self.schemas[name]["additionalProperties"], False, name)
        for name, kinds in (("ApprovalReply", ["approval", "question"]),
                            ("ApprovalAnswer", ["single", "multiple", "text"]),
                            ("ApprovalBody", ["approval", "question", "secret"])):
            variants = self.schemas[name]["oneOf"]
            self.assertEqual([v["properties"]["kind"]["const"] for v in variants], kinds)
            self.assertTrue(all(v["additionalProperties"] is False for v in variants), name)
        self.assertEqual(self.schemas["ApprovalChoice"]["enum"], ["accept", "decline", "cancel"])
        self.assertIs(self.schemas["AuthInitRequest"]["properties"]["confirmation_code"]["writeOnly"], True)
        self.assertIs(self.schemas["ApprovalSecretSubmit"]["properties"]["value"]["writeOnly"], True)
        self.assertNotIn("t3", self.schemas["ApprovalsResponse"]["required"])

    def test_operation_metadata(self):
        for path, operations in self.paths.items():
            for verb, operation in operations.items():
                with self.subTest(path=path, verb=verb):
                    self.assertIn(operation["x-audience"], {"Ui", "Operator", "Internal"})
                    # A pairing request only opens a pending grant. Approval needs daemon auth.
                    public = ("/v1/health", "/v1/auth/status", "/v1/auth/login", "/v1/pairing/begin")
                    security = [] if path in public else [{"bearerAuth": []}]
                    if path == "/v1/peers/estop":
                        security = [{"peerSession": [], "peerSignature": []}]
                        self.assertEqual(self.schemes["peerSession"]["name"], "Authorization")
                        self.assertEqual(self.schemes["peerSignature"]["name"], "x-orbis-peer-signature")
                        self.assertEqual(verb, "post")
                    if path == "/v1/auth/init":
                        security = [{"localBootstrapCookie": []}]
                    if path in OWNER_ONLY:
                        security = [{name: []} for name in SESSION_SCHEMES]
                    if path in SESSION_OR_BEARER or path in MEDIA or path == "/v1/approvals" or verb in THREAD_READ.get(path, {}):
                        security.extend({name: []} for name in SESSION_SCHEMES)
                    if path == LOGOUT:
                        security = [{name: []} for name in SESSION_SCHEMES] + [{}]
                    self.assertEqual(operation["security"], security)
                    self.assertTrue(operation["summary"])
                    self.assertTrue(operation["responses"])

    def test_thread_search_and_work_clients(self):
        apps = [ROOT / app / "src/generated" for app in ("desktop", "mobile")]
        routes = [(ROOT / "web/assets/generated/v1-routes.js").read_text(encoding="utf-8")]
        routes.extend((app / "v1-client.ts").read_text(encoding="utf-8") for app in apps)
        contracts = [(app / "v1-contract.ts").read_text(encoding="utf-8") for app in apps]
        for path, methods in (SESSION_OR_BEARER | THREAD_READ).items():
            self.assertEqual(set(self.paths[path]), set(methods), path)
            for verb, (audience, request, response) in methods.items():
                with self.subTest(path=path, verb=verb):
                    op = self.paths[path][verb]
                    self.assertEqual(op["x-audience"], audience)
                    name = method_name(verb, path)
                    for source in routes:
                        self.assertIn(f'  {name}: "{path}",', source)
                    self.assertEqual("requestBody" in op, request is not None)
                    parts = [(op["responses"]["2XX"], response, "V1Responses")]
                    if request:
                        self.assertEqual(op["requestBody"]["required"],
                                         request not in ("BacklogPromotion", "RunScheduleRequest", "ThreadInterruptRequest", "ThreadBookmarkRestoreRequest"))
                        parts.append((op["requestBody"], request, "V1Requests"))
                    for part, schema, table in parts:
                        ref = part["content"]["application/json"]["schema"]["$ref"]
                        self.assertEqual(ref, "#/components/schemas/" + schema)
                        for source in contracts:
                            mapping = source.split(f"export type {table} = {{", 1)[1].split("};", 1)[0]
                            self.assertIn(f"  {name}: {schema};", mapping)

    def test_search_and_paging_parameters(self):
        for path, names in (
            ("rag/threads/search", {"q", "query", "project_id", "thread_id", "role", "limit", "include_delegates"}),
            ("threads", {"view", "include_children", "project", "archived", "limit", "cursor"}),
            ("threads/{id}", {"max_bytes", "cursor", "full", "preview", "include_delegates", "subthreads_limit", "subthreads_cursor"}),
            ("integrations/t3/threads", {"offset", "limit", "view"}),
            ("integrations/t3/threads/{id}",
             {"limit", "tail", "before", "since_position", "view", "max_bytes", "max_chars", "before_id", "before_seq", "before_trace_id",
              "subthreads_limit", "subthreads_cursor"}),
            ("integrations/t3/outputs", {"limit", "cursor"}),
        ):
            params = self.paths["/v1/" + path]["get"]["parameters"]
            self.assertEqual({p["name"] for p in params if p["in"] == "query"}, names)
        self.assertEqual(self.schemas["ThreadRagQuery"]["required"], ["query"])
        self.assertEqual(self.schemas["PromptRequest"]["required"], ["prompt"])
        self.assertFalse(self.schemas["RunScheduleRequest"]["additionalProperties"])

    def test_thread_output(self):
        param, = self.paths["/v1/thread-output"]["get"]["parameters"]
        self.assertEqual((param["name"], param["in"], param["required"]), ("id", "query", True))
        schema = param["schema"]
        self.assertEqual((schema["type"], schema["minLength"], schema["maxLength"]), ("string", 1, 128))
        for valid in ("a:b", "mcp:launch:abc_123-v1.0", "_local"):
            self.assertRegex(valid, schema["pattern"])
        for invalid in ("", ".", "a..b", "a%3Ab", "a/b", "a&id=b"):
            self.assertNotRegex(invalid, schema["pattern"])
        output = self.schemas["ThreadOutputResponse"]
        self.assertCountEqual(output["required"], ["ok", "thread_id", "messages"])
        self.assertIs(output["properties"]["ok"]["const"], True)
        self.assertEqual(output["properties"]["thread_id"]["type"], "string")
        messages = output["properties"]["messages"]
        self.assertEqual(messages["maxItems"], 200)
        self.assertEqual(messages["items"]["$ref"], "#/components/schemas/ThreadOutputMessage")
        message = self.schemas["ThreadOutputMessage"]
        self.assertCountEqual(message["required"], ["role", "content"])
        for field in ("role", "content", "timestamp"):
            self.assertEqual(message["properties"][field]["type"], "string")

    def test_bookmark_save_limits_client_control(self):
        request = self.schemas["ThreadBookmarkSaveRequest"]
        self.assertFalse(request["additionalProperties"])
        self.assertNotIn("generation", request["properties"])
        source = request["properties"]["source"]["anyOf"]
        self.assertIn({"$ref": "#/components/schemas/BookmarkSaveSource"}, source)
        self.assertCountEqual(self.schemas["BookmarkSaveSource"]["enum"], ["manual", "external_hook"])
        self.assertIn("auto_clear", self.schemas["BookmarkSource"]["enum"])

    def test_interrupt_requires_a_matching_prompt_when_specified(self):
        request = self.schemas["ThreadInterruptRequest"]
        self.assertFalse(request["additionalProperties"])
        self.assertFalse(request.get("required"))
        expected = request["properties"]["expected_prompt_id"]
        output = self.paths["/v1/thread-output"]["get"]["parameters"][0]["schema"]
        for key in ("type", "minLength", "maxLength", "pattern"):
            self.assertEqual(expected[key], output[key])
        response = self.schemas["ThreadInterruptResponse"]
        self.assertCountEqual(response["required"], ["thread_id", "interrupt_requested"])
        self.assertIs(response["properties"]["interrupt_requested"]["const"], True)
        codes = self.paths["/v1/threads/{id}/interrupt"]["post"]["responses"]
        self.assertEqual(codes["202"]["content"], codes["2XX"]["content"])
        self.assertEqual(codes["409"]["content"], codes["default"]["content"])

    def test_peer_readiness_is_the_only_explicit_view(self):
        params = self.paths["/v1/peers"]["get"]["parameters"]
        view = next(p["schema"] for p in params if p["name"] == "view")
        self.assertEqual(view["enum"], ["readiness"])
        self.assertNotIn("default", view)

    def test_thread_views_and_delivery(self):
        def query(path):
            return {p["name"]: p["schema"] for p in self.paths[path]["get"]["parameters"] if p["in"] == "query"}

        summary = self.schemas["ThreadSummary"]
        self.assertNotIn("messages", summary["properties"])
        self.assertIn("message_count", summary["required"])
        self.assertIn('"null"', json.dumps(summary["properties"]["message_count"]))
        self.assertEqual(query("/v1/threads")["view"]["enum"], ["full", "summary"])
        self.assertEqual(query("/v1/threads")["include_children"]["enum"], ["1"])
        self.assertEqual(query("/v1/threads/{id}")["include_delegates"]["enum"], [0])
        reads = self.schemas["ThreadResponse"]["properties"]
        self.assertIn("/schemas/Delegate", json.dumps(reads["delegates"]))
        self.assertIs(reads["delegates_unavailable"]["const"], True)
        summaries = self.schemas["T3ThreadsResponse"]["properties"]["threads"]["items"]
        self.assertCountEqual([v["$ref"].split("/")[-1] for v in summaries["anyOf"]],
                              ["T3ThreadSummary", "T3DetachedSummary"])
        self.assertIn("parent_thread_id", self.schemas["T3ThreadSummary"]["properties"])
        self.assertEqual(self.schemas["T3ThreadResponse"]["properties"]["snapshot_status"]["const"], "degraded")
        for key in ("T3ThreadsResponse", "T3ThreadResponse", "T3DetachedSummary"):
            self.assertIs(self.schemas[key]["properties"]["detached"]["const"], True)
        child = self.schemas["ThreadListChild"]
        self.assertEqual(child["properties"]["source"]["enum"], ["t3", "delegate"])
        self.assertIn("parent_thread_id", child["required"])
        for view in self.schemas["ThreadListResponse"]["anyOf"]:
            self.assertIn("ThreadListChild", json.dumps(view["properties"]["threads"]["items"]))
        for name in ("T3RecentOutput", "T3Message", "T3Output"):
            self.assertEqual(self.schemas[name]["properties"]["image_refs"]["maxItems"], 16)
            self.assertNotIn("image_refs", self.schemas[name]["required"])
        self.assertEqual(query("/v1/threads")["cursor"]["pattern"], "^[0-9a-f]{80}$")
        for path in ("/v1/threads/{id}", T3 + "/outputs"):
            pattern = query(path)["cursor"]["pattern"]
            self.assertRegex("010a", pattern)
            for bad in ("0", "zz", "a-b"):
                self.assertNotRegex(bad, pattern)
        self.assertEqual(query(T3 + "/threads/{id}")["max_bytes"]["maximum"], 256 * 1024)
        self.assertEqual(query("/v1/threads/{id}")["max_bytes"]["maximum"], 768 * 1024)
        for path in (T3 + "/threads", T3 + "/threads/{id}/send"):
            self.assertFalse(any(p["in"] == "query" for p in self.paths[path]["post"].get("parameters", [])))
        send = self.schemas["T3SendRequest"]
        self.assertEqual(send["required"], ["message"])
        self.assertEqual(send["properties"]["mode"]["enum"], ["auto", "queue", "steer"])
        self.assertIn("client_request_id", send["properties"])
        retry = send["properties"]["retry_only"]
        self.assertEqual(retry["type"], "boolean")
        self.assertIs(retry["default"], False)
        self.assertIn("client_request_id", retry["description"])
        self.assertNotIn("client_request_id", json.dumps(self.schemas["T3CreateRequest"]))
        expansion = self.paths[T3 + "/threads/{id}/messages/{message_id}"]["get"]
        self.assertEqual([(p["name"], p["in"], p["required"]) for p in expansion["parameters"]],
                         [("id", "path", True), ("message_id", "path", True)])

    def test_append_views_and_media(self):
        plain, trace, tool = self.schemas["ThreadAppendRequest"]["anyOf"]
        self.assertFalse(tool["additionalProperties"])
        self.assertCountEqual(tool["required"], ["role", "content", "tool_result"])
        self.assertEqual(tool["properties"]["role"]["const"], "assistant")
        self.assertIs(tool["properties"]["partial"]["const"], False)
        for field in ("id", "metadata", "finish_reason"):
            self.assertNotIn(field, tool["properties"])
        result = self.schemas["ThreadToolResult"]
        self.assertCountEqual(result["required"], ["project_id", "tool"])
        self.assertIn("tool_call_id", result["properties"])
        self.assertFalse(result["additionalProperties"])
        self.assertEqual(plain["properties"]["response_view"]["enum"], ["full", "receipt"])
        self.assertNotIn("response_view", plain["required"])
        self.assertFalse(plain["additionalProperties"])
        self.assertEqual(trace["properties"]["role"]["const"], "assistant")
        self.assertEqual(trace["properties"]["response_view"]["const"], "receipt")
        self.assertEqual(self.schemas["ThreadAssistantTrace"]["required"], ["rag_trace"])
        self.assertIn("rag_context_preview", self.schemas["ThreadAssistantTrace"]["properties"])
        responses = self.paths["/v1/threads/{id}/messages"]["post"]["responses"]
        self.assertEqual(responses["201"]["content"], responses["2XX"]["content"])
        self.assertEqual(set(self.schemas["ThreadReceipt"]["required"]), {"thread_id", "updated_at", "message_count"})
        for path in MEDIA:
            content = self.paths[path]["get"]["responses"]["2XX"]["content"]
            expected = {"image/png", "image/jpeg", "image/gif", "image/webp"}
            if path == "/v1/media/local":
                expected.update({"image/svg+xml", "video/mp4", "video/webm", "video/quicktime",
                                 "audio/mpeg", "audio/wav", "audio/ogg", "audio/mp4", "application/pdf"})
            self.assertEqual(set(content), expected)
            self.assertTrue(all(part["schema"]["format"] == "binary" for part in content.values()))

    def test_core_payload_references(self):
        # A regeneration must not silently drop a request, response or nested definition.
        rows = self.schemas["BinaryDiagnostics"]["properties"]["binaries"]
        self.assertEqual((rows["minItems"], rows["maxItems"]), (4, 4))
        self.assertEqual(rows["items"]["$ref"], "#/components/schemas/BinaryDiagnostic")
        reads = ("health", "ready", "status", "auth/status", "schedules", "loops/catalog",
                 "backlog", "delegates", "providers", "providers/auth", "toggles", "approvals",
                 "secrets/pending", "diagnostics/binaries")
        writes = ("auth/login", "schedules", "loops/toggle", "backlog", "delegates",
                  "toggles", "approvals/{id}/decide", "approvals/{id}/respond", "approvals/{id}/check",
                  "secrets/{id}/submit", "secrets/{id}/cancel", "auth/init")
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
            body = re.sub(
                r"(?m)^\s*#\[serde\([^)]*\bskip(?:_deserializing)?\b[^)]*\)\]\s*\n\s*(?:pub(?:\(\w+\))?\s+)?\w+\s*:[^\n]*",
                "",
                body,
            )
            declarations = re.findall(
                r'(?m)^(?:[ \t]*#\[serde\([^)]*?\brename\s*=\s*"(\w+)"[^)]*\)\]\s*\n)?'
                r'[ \t]*(?:pub(?:\(\w+\))?\s+)?(\w+)\s*:',
                body,
            )
            return {wire or field for wire, field in declarations}

        # The schedule HTTP wrapper flattens its inner request beside client_request_id.
        schedules = "schedules/types.rs"
        wrapper = fields(schedules, "CreateScheduleBody")
        wrapper.remove("schedule")
        for schema, expected in (
            ("PromptRequest", fields("web_host_routes/prompt_contract.rs", "PromptRequest")),
            ("ThreadPatch", fields("threads/model.rs", "ThreadPatch")),
            ("ThreadRagQuery", fields("thread_rag.rs", "ThreadRagQuery")),
            ("RagEngineUpdate", fields("rag_config.rs", "RagEngineUpdate")),
            ("TogglePatch", fields("toggles/state.rs", "TogglePatch")),
            ("EngineSettings", fields("toggles/state.rs", "EngineSettings")),
            ("ProviderSettings", fields("toggles/providers.rs", "ProviderTogglePatch")),
            ("CreateScheduleRequest", wrapper | fields(schedules, "CreateScheduleRequest")),
            ("DelegateRequest", fields("http/bodies.rs", "CreateDelegateBody")),
            ("LoopEdit", fields("modular_choices/resolution.rs", "LoopToggleRequest")),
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
                         "live", "threads", "threads/{id}", "integrations/t3/threads",
                         "integrations/t3/threads/{id}", "rag/query"):
            responses = self.paths["/v1/" + resource]["get"]["responses"]
            self.assertNotIn("content", responses["304"])
            if resource in ("status", "providers", "delegates"):
                self.assertIn("content", responses["default"])
        for resource in ("threads", "integrations/t3/threads"):
            self.assertNotIn("304", self.paths["/v1/" + resource]["post"]["responses"])

    def test_operations_are_dispatched(self):
        # Include mounted helper policies (notably DriftRoute::allow) alongside direct dispatch.
        actual = daemon_operations(DAEMON, routing_source())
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
        self.assertIn("/v1/hooks/", webhook_formats())
        self.assertNotIn("/api/hooks/", webhook_formats())
        self.assertNotIn("/v1/hooks/", groups.get("/v1/hooks", []))
        self.assertNotIn("/api/hooks", groups)
        self.assertIn("/v1/hook-modules/toggle", groups["/v1/hook-modules"])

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

    def test_hygiene_async_run_receipt_and_report_schema(self):
        run = self.paths["/v1/hygiene/run"]["post"]["responses"]["2XX"]["content"]["application/json"]["schema"]
        self.assertEqual(set(run["required"]), {"accepted", "run_id", "reason", "dry_run", "status_url"})
        self.assertIs(run["properties"]["accepted"]["const"], True)
        status = self.paths["/v1/hygiene/status"]["get"]["responses"]["2XX"]["content"]["application/json"]["schema"]
        report = status["properties"]["last_report"]["anyOf"][0]["properties"]
        for field in ("run_id", "budget_exhausted", "next_root", "last_attempt", "child_cursors", "error"):
            self.assertIn(field, report)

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
