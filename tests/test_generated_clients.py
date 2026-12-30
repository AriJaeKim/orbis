"""Offline contract, generated export and raw route regression checks."""
import base64
from collections import Counter
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools.generate_v1_clients import contract_types, method_name, operations, query_types
    from tools.wiring_ratchet import base_inventory
finally:
    sys.path.pop(0)

CLIENTS = ("desktop/src/generated/v1-client.ts", "mobile/src/generated/v1-client.ts")
THREAD_CLIENTS = tuple(path.replace("v1-client", "v1-threads") for path in CLIENTS)
CONTRACTS = tuple(path.replace("v1-client", "v1-contract") for path in CLIENTS)
DELEGATION_TYPES = tuple(path.replace("v1-client", "v1-delegation") for path in CLIENTS)
LIFECYCLE_TYPES = tuple(path.replace("v1-client", "v1-lifecycle") for path in CLIENTS)
POOL_TYPES = tuple(path.replace("v1-client", "v1-pools") for path in CLIENTS)
WORK_TYPES = tuple(path.replace("v1-client", "v1-work") for path in CLIENTS)
MEMORY_TYPES = tuple(path.replace("v1-client", "v1-project-memory") for path in CLIENTS)
ONBOARDING_TYPES = tuple(path.replace("v1-client", name) for path in CLIENTS for name in ("v1-onboarding", "v1-peers"))
MAILBOX_TYPES = tuple(path.replace("v1-client", "v1-mailbox") for path in CLIENTS)
SCHEDULE_TYPES = tuple(path.replace("v1-client", "v1-schedules") for path in CLIENTS)
APPROVAL_TYPES = tuple(path.replace("v1-client", "v1-approvals") for path in CLIENTS)
AUTHORING_CLIENTS = tuple(path.replace("v1-client", "v1-authoring") for path in CLIENTS)
PACING = ("web/assets/generated/pacing-modes.js",
          *(path.replace("v1-client", "pacing-modes") for path in CLIENTS))
WEB = "web/assets/generated/v1-routes.js"
BASELINE = ROOT / "docs/raw_route_literal_baseline.json"
INITIAL_SHA256 = "6bd13acd7c7e3e5d9254d034298fd7cfabafc27b67dd661665de8156a45cf7b4"
# Count duplicates and interpolated templates too. Deliberately conservative in comments.
LITERAL = re.compile(
    r"""(?P<quote>['"]|(?P<template>`))"""
    r"""(?:\\[\s\S]|(?!(?P=quote))(?(template)[^\\]|[^\\\r\n]))*?"""
    r"""(?<!@tauri-apps)(?P<route>/(?:v1|api)/(?:\\.|(?!(?P=quote))[^\\\r\n])*)(?P=quote)"""
)


# Independent of the generated spec so a dropped operation cannot pass by regenerating all clients.
AUDITED_ROUTES = {
    "/v1/analytics/fleet-scorecard": {"GET"},
    "/v1/analytics/export": {"GET"},
    "/v1/analytics/digest/weekly": {"GET"},
    "/v1/token-efficiency/status": {"GET"},
    "/v1/token-efficiency/apply": {"POST"},
    "/v1/token-efficiency/rollback": {"POST"},
    "/v1/peers/pairing-code": {"POST"},
    "/v1/peers": {"GET", "POST"},
    "/v1/delegation/balance": {"GET"},
    "/v1/delegation/balance/policy": {"PUT"},
    "/v1/projects/{project_id}/memory": {"GET", "POST"},
    "/v1/projects/{project_id}/memory/{id}": {"PATCH", "DELETE"},
    "/v1/models/drift": {"GET"},
    "/v1/models/drift/catalog": {"GET"},
    "/v1/models/drift/catalog/ack": {"POST"},
    "/v1/models/drift/config": {"PATCH"},
    "/v1/models/drift/outcome": {"POST"},
    "/v1/models/probe": {"POST"},
    "/v1/prs": {"GET"},
    "/v1/prs/settings": {"PUT"},
    "/v1/updater/check": {"POST"},
    "/v1/prs/watch": {"POST"},
    "/v1/prs/watch/{id}": {"DELETE"},
    "/v1/prs/{id}/ci-logs": {"GET"},
    "/v1/prs/{id}/ci-rerun": {"POST"},
    "/v1/approvals": {"GET"},
    "/v1/approvals/{id}/decide": {"POST"},
    "/v1/approvals/{id}/respond": {"POST"},
    "/v1/approvals/{id}/check": {"POST"},
    "/v1/backlog/bookmarks": {"GET", "PUT"},
    "/v1/rag/telemetry": {"GET"},
    "/v1/team/roster": {"GET"},
    "/v1/team/invite": {"POST"},
    "/v1/team/role": {"POST"},
    "/v1/glasses/hud": {"GET"},
    "/v1/auth/logout": {"POST"},
    "/v1/rag/query": {"GET", "POST"},
    "/v1/custom-scripts": {"GET", "POST"},
    "/v1/hook-timers": {"GET", "POST"},
    "/v1/integrations/t3": {"GET"},
    "/v1/integrations/t3/threads": {"GET", "POST"},
    "/v1/integrations/t3/threads/{id}": {"GET"},
    "/v1/integrations/t3/threads/{id}/messages/{message_id}": {"GET"},
    "/v1/integrations/t3/threads/{id}/send": {"POST"},
    "/v1/integrations/t3/outputs": {"GET"},
    "/v1/integrations/t3/attachments/{id}": {"GET"},
    "/v1/threads/{id}/profile": {"GET", "PATCH"},
    "/v1/threads/{id}/health": {"GET"},
    "/v1/threads/{id}/bookmark": {"GET", "POST"},
    "/v1/threads/{id}/restore": {"POST"},
    "/v1/threads/{id}/lifecycle/evaluate": {"POST"},
    "/v1/threads/{id}/clear": {"POST"},
    "/v1/threads/{id}/messages": {"POST"},
    "/v1/threads/{id}/interrupt": {"POST"},
    "/v1/thread-output": {"GET"},
    "/v1/media/local": {"GET"},
    "/v1/file-policy": {"GET", "POST"},
    "/v1/memory-files": {"GET"},
    "/v1/feature-requests": {"GET", "POST"},
    "/v1/backlog": {"GET", "POST"},
    "/v1/worktrees/prune": {"POST"},
    "/v1/cores/verify": {"POST"},
    "/v1/coach/tick": {"POST"},
    "/v1/coach/lessons": {"GET"},
    "/v1/dispatch/evaluate": {"POST"},
    "/v1/cutover/readiness": {"GET"},
    "/v1/standalone/cutover": {"GET"},
    "/v1/schedules/{id}/notepad": {"DELETE", "GET", "PUT"},
}


def relative_module_offsets(sources):
    """Parse candidate files in one pass. Never exempt a path by its spelling alone."""
    if not sources:
        return {}
    return node(r"""
        import {readFileSync} from 'node:fs';
        import {createRequire} from 'node:module';
        const require = createRequire(import.meta.url);
        const ts = require(require.resolve('typescript', {paths: ['desktop', 'mobile']}));
        const offsets = {};
        for (const [path, source] of Object.entries(JSON.parse(readFileSync(0, 'utf8')))) {
            const file = ts.createSourceFile(path, source, ts.ScriptTarget.Latest);
            if (file.parseDiagnostics.length) continue;  // No exemptions from error recovery.
            offsets[path] = [];
            for (const stmt of file.statements) {
                if (!ts.isImportDeclaration(stmt) && !ts.isExportDeclaration(stmt)) continue;
                const spec = stmt.moduleSpecifier;
                if (!spec || !ts.isStringLiteral(spec)) continue;
                if (!/^\.\.?\/[^:?#\\]+$/.test(spec.text)) continue;
                // TypeScript uses UTF-16 offsets. Python indexes Unicode code points.
                offsets[path].push([...source.slice(0, spec.getStart(file))].length);
            }
        }
        console.log(JSON.stringify(offsets));
    """, json.dumps(sources).encode())


def rejoin_wrapped(source):
    """Undo the line wrapping of long page strings, where each continuation is indented further than the last.

    Strings the page already split keep one indent and stay separate literals.
    """
    out, indent = [], 0
    for line in source.splitlines():
        deeper = len(line) - len(line.lstrip())
        if out and out[-1].endswith('" +') and line.lstrip().startswith('"') and deeper > indent:
            out[-1] = out[-1][:-3] + line.lstrip()[1:]
        else:
            out.append(line)
        indent = deeper
    return "\n".join(out)


def inventory(root=ROOT):
    literals = {}
    candidates = {}
    page = Counter()
    for folder in ("desktop/src", "mobile/src", "web"):
        for file in (root / folder).rglob("*"):
            path = file.relative_to(root).as_posix()
            if path in (*CLIENTS, WEB):
                continue
            if path != "web/index.html" and file.suffix.lower() not in {
                ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts",
            }:
                continue
            source = file.read_text(encoding="utf-8")
            matches = list(LITERAL.finditer(source))
            if path.startswith("web/assets/bundles/"):
                # Code moved out of the page keeps the page's own baseline.
                page.update(m["route"] for m in LITERAL.finditer(rejoin_wrapped(source)))
                continue
            if matches:
                literals[path] = {m.start(): m["route"] for m in matches}
                if file.suffix != ".html" and any(m[0][1:].startswith(("./", "../")) for m in matches):
                    candidates[path] = source
    for path, offsets in relative_module_offsets(candidates).items():
        for offset in offsets:
            literals[path].pop(offset, None)
    counts = {path: Counter(entries.values()) for path, entries in literals.items() if entries}
    if page:
        counts["web/index.html"] = counts.get("web/index.html", Counter()) + page
    return {path: dict(entries) for path, entries in counts.items()}


def additions(current, previous):
    return {file: extra for file, counts in current.items()
            if (extra := Counter(counts) - Counter(previous.get(file, {})))}


def expected_routes():
    paths = json.loads((ROOT / "docs/openapi.v1.json").read_bytes())["paths"]
    return {method_name(verb, path):
            [verb.upper(), path] for path, item in paths.items() for verb in item
            if verb in "get put post delete options head patch trace".split()}


def bind_ids(path):
    if path == "/v1/thread-output":
        return path + "?id=apr-test"
    if path in {"/v1/media/local", "/v1/media/probe"}:
        return path + "?path=apr-test"
    if "{message_id}" in path:
        return path.replace("{id}", "apr-test").replace("{message_id}", "mem-test")
    if "{project_id}" in path:
        return path.replace("{project_id}", "apr-test").replace("{id}", "mem-test")
    return path.replace("{id}", "apr-test").replace("{run}", "mem-test")


def node(script, source):
    return json.loads(subprocess.check_output(
        ["node", "--input-type=module", "-e", script], input=source, cwd=ROOT))


class GeneratedClients(unittest.TestCase):
    def test_thread_and_media_generation(self):
        def read(content, *params):
            return {"get": {"parameters": [
                {"in": "query", "name": name, "schema": field, "required": False} for name, field in params
            ], "responses": {"2XX": {"content": content}}}}

        binary = {"image/png": {"schema": {"type": "string", "format": "binary"}}}
        message = {"application/json": {"schema": {"$ref": "#/components/schemas/T3Message"}}}
        spec = {"components": {"schemas": {}}, "paths": {
            "/v1/media/local": read(binary),
            "/v1/integrations/t3/attachments/{id}": read(binary),
            "/v1/integrations/t3/threads/{id}/messages/{message_id}": read(message),
            "/v1/threads": read({"application/json": {"schema": {}}}, ("view", {"enum": ["full", "summary"]})),
        }}
        routes = operations(spec)
        api = contract_types(spec, routes)[0]
        self.assertIn("getMediaLocal: Uint8Array;", api)
        self.assertIn("getIntegrationsT3AttachmentsId: Uint8Array;", api)
        self.assertIn("getIntegrationsT3ThreadsIdMessagesMessageId: T3Message;", api)
        self.assertIn('view?: "full" | "summary"', query_types(spec, routes)["getThreads"])
        with self.assertRaises(ValueError):
            operations({"paths": {"/v1/threads/{message_id}": read(message)}})
        binary["image/png"]["schema"].pop("format")
        with self.assertRaises(ValueError):
            contract_types(spec, routes)

    def test_audited_operations(self):
        routes = expected_routes().values()
        for path, methods in AUDITED_ROUTES.items():
            with self.subTest(path=path):
                self.assertEqual({verb for verb, route in routes if route == path}, methods)

    def test_conditional_stop_identity_is_delete_only(self):
        spec = json.loads((ROOT / "docs/openapi.v1.json").read_bytes())
        routes = spec["paths"]["/v1/estop"]
        self.assertEqual(routes["delete"]["parameters"], [
            {"in": "query", "name": name, "required": False, "schema": {"type": "string"}}
            for name in ("activated_at", "activated_by")
        ])
        for method in ("get", "post"):
            self.assertFalse(routes[method].get("parameters"))

    def test_local_media_path_query(self):
        path = "/v1/media/local"
        self.assertEqual(expected_routes()["getMediaLocal"], ["GET", path])
        operation = json.loads((ROOT / "docs/openapi.v1.json").read_bytes())["paths"][path]["get"]
        self.assertEqual(operation["parameters"][1:], [
            {"in": "query", "name": "download", "required": False, "schema": {"type": "integer", "enum": [1]}},
            *[{"in": "header", "name": key, "required": False, "schema": {"type": "string"}} for key in ("Range", "If-Range")],
        ])
        self.assertEqual(operation["parameters"][:1], [
            {"in": "query", "name": "path", "required": True, "schema": {"type": "string"}},
        ])

    def test_byte_drift(self):
        with TemporaryDirectory() as tmp:
            subprocess.run([sys.executable, "-I", "tools/generate_v1_clients.py", "--output-root", tmp],
                           check=True, cwd=ROOT)
            for path in (*CLIENTS, *THREAD_CLIENTS, *CONTRACTS, *WORK_TYPES, *MEMORY_TYPES, *DELEGATION_TYPES,
                         *ONBOARDING_TYPES, *APPROVAL_TYPES, *MAILBOX_TYPES, *AUTHORING_CLIENTS, *LIFECYCLE_TYPES,
                         *SCHEDULE_TYPES, *POOL_TYPES, *PACING, WEB):
                with self.subTest(path=path):
                    self.assertEqual((ROOT / path).read_bytes(), (Path(tmp) / path).read_bytes())

            stale = Path(tmp) / WEB
            stale.write_bytes(b"stale")
            result = subprocess.run([sys.executable, "-I", "tools/generate_v1_clients.py", "--check", "--output-root", tmp],
                                    cwd=ROOT, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(WEB, result.stderr.decode())
            self.assertEqual(stale.read_bytes(), b"stale")

    def test_web_exports(self):
        subprocess.run(["node", "--check", WEB], cwd=ROOT, check=True)
        result = node("""
            import {readFileSync} from 'node:fs';
            const mod = await import('data:text/javascript;base64,' + readFileSync(0).toString('base64'));
            const routes = mod.V1_ROUTES;
            const route = mod.v1Route;
            const t3 = "/v1/integrations/t3/threads/";
            for (const op of ["getThreadsIdProfile", "patchThreadsIdProfile", "getThreadsIdHealth",
                              "getThreadsIdBookmark", "postThreadsIdBookmark", "postThreadsIdRestore",
                              "postThreadsIdLifecycleEvaluate"]) {
                const raw = "t3:mcp:launch:" + "a".repeat(64);
                if (route(op, raw) !== routes[op].replace("{id}", encodeURIComponent(raw)))
                    throw new Error("thread key encoding");
            }
            if (route("postThreadsIdLifecycleEvaluate", "t3:abc") !== "/v1/threads/t3%3Aabc/lifecycle/evaluate")
                throw new Error("lifecycle evaluate t3 key encoding");
            if (routes.postThreadsIdClear !== "/v1/threads/{id}/clear")
                throw new Error("missing postThreadsIdClear route");
            if (route("postThreadsIdClear", "thr-1") !== "/v1/threads/thr-1/clear")
                throw new Error("clear native thread encoding");
            const expand = "getIntegrationsT3ThreadsIdMessagesMessageId";
            if (route(expand, "mcp:launch:1", "turn%3A2") !== t3 + "mcp%3Alaunch%3A1/messages/turn%253A2")
                throw new Error("T3 IDs must be encoded exactly once");
            if (route("getMediaLocal", "a/b &?.png") !== "/v1/media/local?path=a%2Fb%20%26%3F.png")
                throw new Error("media query");
            if (route("getMediaProbe", "a/b &?.png") !== "/v1/media/probe?path=a%2Fb%20%26%3F.png")
                throw new Error("probe query");
            if (route("getMediaLocal", "a.pdf", undefined, {download:1}) !== "/v1/media/local?path=a.pdf&download=1")
                throw new Error("media download");
            if (route("getThreadOutput", "a:b") !== "/v1/thread-output?id=a%3Ab")
                throw new Error("thread output query");
            if (route("getThreads", undefined, undefined, {view:"summary", archived:false}) !==
                "/v1/threads?view=summary&archived=false") throw new Error("summary query");
            for (const args of [["getThreadOutput"], ["getThreadOutput", ""], ["getThreadOutput", "a%3Ab"],
                                ["getMediaLocal"], [expand, "t"], [expand, "t", "../x"],
                                [expand, "t", "a%zz"], [expand, "t%2F", "m"], ["getThreadsId", "mcp:x"],
                                ["postThreadsIdClear", "t3:abc"]]) {
                let rejected = false;
                try { route(...args); } catch { rejected = true; }
                if (!rejected) throw new Error("invalid route " + args);
            }
            console.log(JSON.stringify([Object.keys(mod).sort(), Object.isFrozen(routes), routes,
                Object.fromEntries(Object.keys(routes).map(k => [k, mod.v1Route(k, "apr-test", "mem-test")]))]));
        """, (ROOT / WEB).read_bytes())
        paths = {name: path for name, (_, path) in expected_routes().items()}
        self.assertEqual(result, [["V1_ROUTES", "v1Route"], True, paths,
                                  {k: bind_ids(v) for k, v in paths.items()}])

    def test_typescript_exports(self):
        expected = expected_routes()
        for path in CLIENTS:
            source = (ROOT / path).read_text(encoding="utf-8")
            self.assertEqual(re.findall(r"^export const (\w+)", source, re.M), ["V1_ROUTES", "V1_CLIENT"])
            self.assertEqual(dict(re.findall(r'^  (\w+): "([^"]+)",', source, re.M)),
                             {name: route for name, (_, route) in expected.items()})
            thread_source = (ROOT / path).with_name("v1-threads.ts").read_text(encoding="utf-8")
            onboarding = (ROOT / path).with_name("v1-onboarding.ts").read_text(encoding="utf-8")
            schedules = (ROOT / path).with_name("v1-schedules.ts").read_text(encoding="utf-8")
            authoring = (ROOT / path).with_name("v1-authoring.ts").read_text(encoding="utf-8")
            backlog = (ROOT / path).with_name("v1-backlog.ts").read_text(encoding="utf-8")
            methods = re.findall(
                r"^ +async (\w+)<", source + thread_source + onboarding + schedules + authoring + backlog, re.M)
            self.assertCountEqual(methods, expected.keys())

    def test_typescript_dispatch(self):
        local = [ROOT / app / "node_modules/typescript/bin/tsc" for app in ("desktop", "mobile")]
        compiler = next((["node", str(path)] for path in local if path.is_file()), None)
        if not compiler:
            tsc = shutil.which("tsc")
            if not tsc:
                if os.environ.get("CI"):
                    self.fail("TypeScript compiler required in CI")
                self.skipTest("TypeScript compiler unavailable")
            compiler = [tsc]
        with TemporaryDirectory() as tmp:
            # Compile positive and negative request examples against each generated client.
            for contract in CONTRACTS:
                examples = Path(tmp) / "requests.ts"
                module = (ROOT / contract).with_suffix("").as_posix()
                client = module.replace("v1-contract", "v1-client")
                examples.write_text(f'import type * as API from "{module}";\n'
                                    f'import {{V1_CLIENT}} from "{client}";\n' + """
                    const request = async (_: string, path: string) => path;
                    V1_CLIENT.getAnalyticsFleetScorecard(request, {repo: "a/b", window: "7d", group_by: "repo"});
                    V1_CLIENT.getAnalyticsExport(request, {format: "csv", gzip: true});
                    V1_CLIENT.getAnalyticsDigestWeekly(request, {end_day: 20261226});
                    // @ts-expect-error exports support JSON and CSV only
                    V1_CLIENT.getAnalyticsExport(request, {format: "html"});
                    const preview: API.V1Requests["postTokenEfficiencyApply"] = {
                        providers: ["claude", "codex"], dry_run: true, codex: {model_reasoning_effort: "high"}
                    };
                    // @ts-expect-error the installer only supports the bounded effort set
                    preview.codex = {model_reasoning_effort: "max"};
                    V1_CLIENT.getTokenEfficiencyStatus(request);
                    V1_CLIENT.getThreads(async (_: "GET", path: "/v1/threads") => path);
                    V1_CLIENT.getThreads(request, {view: "summary", archived: false});
                    V1_CLIENT.getThreadsId(request, "t", {preview: 1});
                    V1_CLIENT.getThreadsId(request, "t", {cursor: "ab", include_delegates: 0});
                    // @ts-expect-error include_delegates only accepts an opt-out
                    V1_CLIENT.getThreadsId(request, "t", {cursor: "ab", include_delegates: 1});
                    V1_CLIENT.postThreadsIdInterrupt(request, "t");
                    const stop: API.V1Requests["postThreadsIdInterrupt"] = {expected_prompt_id: "p:1"};
                    // @ts-expect-error null must not turn a targeted stop into a thread-wide stop
                    stop.expected_prompt_id = null;
                    const cancellation: API.V1Responses["postThreadsIdInterrupt"] = {
                        thread_id: "t", interrupt_requested: true
                    };
                    const detached: API.T3ThreadsResponse = {detached: true, next_offset: null,
                        threads: [{source: "t3", id: "t", title: "Saved", status: "detached", detached: true}]};
                    const toolOutput: API.V1Requests["postThreadsIdMessages"] = {
                        role: "assistant", content: "ok", response_view: "receipt",
                        tool_result: {project_id: "proj", tool: "check", exit_status: 0}
                    };
                    V1_CLIENT.getThreadOutput(request, "a:b");
                    // @ts-expect-error the output query always requires a thread ID
                    V1_CLIENT.getThreadOutput(request);
                    const output: API.V1Responses["getThreadOutput"] = {
                        ok: true, thread_id: "a:b", messages: [{role: "assistant", content: "ok"}]
                    };
                    V1_CLIENT.getMediaLocal(request, "images/image.jpg");
                    // @ts-expect-error the daemon requires a local path
                    V1_CLIENT.getMediaLocal(request);
                    // @ts-expect-error unsupported list projection
                    V1_CLIENT.getThreads(request, {view: "compact"});
                    const send: API.V1Requests["postIntegrationsT3ThreadsIdSend"] = {
                        message: "ok", mode: "steer", client_request_id: "ui-1", upload_ids: ["upload"]
                    };
                    send.retry_only = true;
                    // @ts-expect-error the receipt check flag must be boolean
                    send.retry_only = "true";
                    // @ts-expect-error unknown delivery mode
                    send.mode = "restart";
                    const append: API.V1Requests["postThreadsIdMessages"] = {
                        role: "assistant", content: "ok", response_view: "receipt",
                        metadata: {rag_trace: {}, rag_context_preview: "summary"}
                    };
                    const child: API.ThreadListChild = {
                        id: "t3:child", parent_thread_id: "t3:root", source: "t3",
                        title: "Child", updated_at: 1, provider: null, model: null
                    };
                    const mixed: API.ThreadListResponse = {schema_version: 1, threads: [child]};
                    const refs: API.T3Message["image_refs"] = ["/v1/integrations/t3/attachments/id"];
                    const count: API.ThreadSummary["message_count"] = null;
                    // @ts-expect-error null means unknown, the field is required
                    const absent: API.ThreadSummary["message_count"] = undefined;
                    const binary: API.V1Responses["getMediaLocal"] = new Uint8Array();
                    const photo: API.V1Responses["getIntegrationsT3AttachmentsId"] = binary;
                    const packet: API.TaskPacket = {version: 1, task_id: "test", objective: "check"};
                    const prompt: API.V1Requests["postPrompt"] = {prompt: "check", task_packet: packet};
                    const search: API.V1Requests["postRagThreadsSearch"] = {query: "check", limit: 5};
                    const engine: API.V1Requests["postRagEngine"] = {engine: "tree_index"};
                    const edit: API.V1Requests["patchThreadsId"] = {pinned: true};
                    const queue: API.V1Requests["postSchedulesIdRun"] = {};
                    V1_CLIENT.deleteSchedulesIdNotepad(request, "sched-1", {key: "last seen"});
                    V1_CLIENT.deleteSchedulesIdNotepad(request, "sched-1", {all: true});
                    // @ts-expect-error all must be a boolean
                    V1_CLIENT.deleteSchedulesIdNotepad(request, "sched-1", {all: "true"});
                    const close: API.V1Requests["postBacklogIdClose"] = {status: "done", receipt: {
                        kind: "merged_pr", reference: "pr", at: "2026-01-01T00:00:00Z", note: "merged"}};
                    // @ts-expect-error only GET accepts the q alias
                    const invalidSearch: API.ThreadRagQuery = {q: "check"};
                    // @ts-expect-error manual runs take no options
                    const invalidRun: API.RunScheduleRequest = {force: true};
                    // @ts-expect-error the daemon rejects null request IDs
                    prompt.client_request_id = null;
                    const worker: API.DelegateRequest = {parent_thread_id: "t", prompt: "check",
                        provider: "auto", task_packet: packet, execution_role: "worker",
                        task_kind: "blind_review", risk_level: "low", scope_size: "small",
                        text_only: true, author_provider: "codex", touched_paths: ["lib.rs"]};
                    // @ts-expect-error dispatch classifications differ from packet kinds
                    const task: API.DelegateRequest["task_kind"] = "implement";
                    // @ts-expect-error receipts must use a defined result status
                    const status: API.ResultReceipt["status"] = "unknown";
                    const memory: API.CreateProjectMemory = {key: "test", category: "build", content: "test"};
                    const pin: API.PatchProjectMemory = {pinned: true};
                    const removeEvidence: API.PatchProjectMemory = {commit_sha: null};
                    // @ts-expect-error project memory edits must change at least one field
                    const emptyEdit: API.PatchProjectMemory = {};
                    const patch: API.TogglePatch = {providers: {codex: {daily_cu_cap: null}}};
                    const loop: API.LoopEdit = {id: "test", provider: null, compute: null, cadence: null};
                    const run: API.LoopRequest = {id: "test", run_now: true};
                    const reset: API.LoopRequest = {id: "test", reset: true};
                    const disable: API.LoopRequest = {id: "test", enabled: false};
                    const clear: API.LoopEdit = {id: "test", provider: null};
                    // @ts-expect-error an edit must include a change
                    const empty: API.LoopRequest = {id: "test"};
                    // @ts-expect-error only true triggers a run
                    const noRun: API.LoopRequest = {id: "test", run_now: false};
                    // @ts-expect-error only true triggers a reset
                    const noReset: API.LoopRequest = {id: "test", reset: false};
                    const schedule: API.CreateScheduleRequest = {
                        name: "test", prompt: "go", cadence: {kind: "interval", interval_secs: 60}
                    };
                    const delegate: API.DelegateRequest = {parent_thread_id: "t", provider: "codex", prompt: "go"};
                    // @ts-expect-error completed is a result, never an initial status
                    schedule.status = "completed";
                    // @ts-expect-error unknown permission mode
                    delegate.permission_mode = "invalid";
                    // @ts-expect-error engine settings require the complete core fields
                    patch.engine_settings = {};
                """ + "".join(
                    f"// @ts-expect-error optional but non-nullable\n{target}.{field} = null;\n"
                    for target, fields in (
                        ("patch", "pq_tls air_gap_mode custom_core experience_level provider_granularity "
                                  "quick_connect auto_routing_rules"),
                        ("loop", "name prompt enabled actions_mode category"),
                        ("schedule", "execution_mode route actions_mode use_schedule_provider client_request_id"),
                        ("delegate", "permission_mode client_request_id"),
                    ) for field in fields.split()
                ), encoding="utf-8")
                subprocess.run([*compiler, "--strict", "--noEmit", "--target", "ES2020", str(examples)],
                               cwd=ROOT, check=True)
            subprocess.run([*compiler, "--strict", "--noUnusedLocals", "--noUnusedParameters",
                            "--target", "ES2020", "--module", "ESNext", "--allowJs", "--checkJs",
                            "--outDir", tmp, *CLIENTS, WEB], cwd=ROOT, check=True)
            for path in CLIENTS:
                compiled = (Path(tmp) / path).with_suffix(".js")
                # Resolve generated runtime imports without a package install.
                source = compiled.read_bytes()
                for name in ("v1-threads", "v1-onboarding", "v1-schedules", "v1-authoring", "v1-backlog"):
                    script = compiled.with_name(name + ".js").read_bytes()
                    module = b"data:text/javascript;base64," + base64.b64encode(script)
                    source = source.replace(f'"./{name}"'.encode(), b'"' + module + b'"')
                result = node("""
                    import {readFileSync} from 'node:fs';
                    const mod = await import('data:text/javascript;base64,' + readFileSync(0).toString('base64'));
                    const exportPath = await mod.V1_CLIENT.getAnalyticsExport(async (_, path) => path, {repo: "a/b", format: "csv"});
                    if (exportPath !== "/v1/analytics/export?repo=a%2Fb&format=csv") throw new Error("analytics query");
                    const calls = {};
                    for (const [key, method] of Object.entries(mod.V1_CLIENT)) {
                        const route = mod.V1_ROUTES[key];
                        const args = route.includes("{") || ["getMediaLocal", "getMediaProbe", "getThreadOutput"].includes(key) ? ["apr-test"] : [];
                        if (route.includes("{message_id}") || route.includes("{run}")
                                || (route.includes("{project_id}") && route.includes("{id}")))
                            args.push("mem-test");
                        calls[key] = await method(async (verb, path) => [verb, path], ...args);
                        if (mod.V1_ROUTES[key].includes("{project_id}") && mod.V1_ROUTES[key].includes("{id}")) {
                            let rejected = false;
                            try { await method(async () => null, "app", "../other"); } catch { rejected = true; }
                            if (!rejected) throw new Error("invalid memory id accepted");
                        }
                        if (mod.V1_ROUTES[key].includes("{")) {
                            let rejected = false;
                            try { await method(async () => null, "../other"); } catch { rejected = true; }
                            if (!rejected) throw new Error("invalid path accepted");
                        }
                    }
                    const client = mod.V1_CLIENT;
                    const pathOnly = async (_, path) => path;
                    if (await client.getMediaProbe(pathOnly, "a/b &?.wav") !== "/v1/media/probe?path=a%2Fb%20%26%3F.wav")
                        throw new Error("probe path encoding");
                    if (await client.getMediaLocal(pathOnly, "a.pdf", 1) !== "/v1/media/local?path=a.pdf&download=1")
                        throw new Error("media download");
                    const profile = await client.patchThreadsIdProfile(pathOnly, "t3:thread:one");
                    if (profile !== "/v1/threads/t3%3Athread%3Aone/profile")
                        throw new Error("profile key encoding");
                    const bookmark = await client.postThreadsIdBookmark(pathOnly, "t3:thread:one");
                    if (bookmark !== "/v1/threads/t3%3Athread%3Aone/bookmark")
                        throw new Error("bookmark key encoding");
                    const evaluation = await client.postThreadsIdLifecycleEvaluate(pathOnly, "t3:thread:one");
                    if (evaluation !== "/v1/threads/t3%3Athread%3Aone/lifecycle/evaluate")
                        throw new Error("lifecycle key encoding");
                    const restore = await client.postThreadsIdRestore(pathOnly, "t3:thread:one");
                    if (restore !== "/v1/threads/t3%3Athread%3Aone/restore")
                        throw new Error("restore key encoding");
                    const output = await client.getThreadOutput(pathOnly, "mcp:launch:abc_123-v1.0");
                    if (output !== "/v1/thread-output?id=mcp%3Alaunch%3Aabc_123-v1.0")
                        throw new Error("thread output encoding");
                    for (const id of [undefined, "", ".", "x..y", "a%3Ab", "x&id=y", "x".repeat(129)]) {
                        let called = false, rejected = false;
                        try { await client.getThreadOutput(async () => { called = true; }, id); }
                        catch { rejected = true; }
                        if (called || !rejected) throw new Error("invalid output ID dispatched");
                    }
                    const detail = await client.getIntegrationsT3ThreadsId(pathOnly, "mcp:1",
                        {before_id:"m%3A1", before_seq:0, before_trace_id:"trace:1"});
                    if (detail !== "/v1/integrations/t3/threads/mcp%3A1?before_id=m%253A1&before_seq=0&before_trace_id=trace%3A1")
                        throw new Error("pagination encoding");
                    const page = await client.getThreads(pathOnly, {view:"summary", cursor:"af", archived:false});
                    if (page !== "/v1/threads?view=summary&cursor=af&archived=false") throw new Error("summary encoding");
                    const delKey = await client.deleteSchedulesIdNotepad(pathOnly, "sched-1", {key: "last seen"});
                    if (delKey !== "/v1/schedules/sched-1/notepad?key=last%20seen")
                        throw new Error("delete notepad key encoding");
                    const delAll = await client.deleteSchedulesIdNotepad(pathOnly, "sched-1", {all: true});
                    if (delAll !== "/v1/schedules/sched-1/notepad?all=true")
                        throw new Error("delete notepad all encoding");
                    let rejected = false;
                    try { await client.getMediaLocal(pathOnly); } catch { rejected = true; }
                    if (!rejected) throw new Error("missing local path accepted");
                    console.log(JSON.stringify([Object.keys(mod).sort(), calls]));
                """, source)
                dispatched = {key: [verb, bind_ids(route)]
                              for key, (verb, route) in expected_routes().items()}
                self.assertEqual(result, [["V1_CLIENT", "V1_ROUTES"], dispatched])

    def test_pacing_modes_have_one_source(self):
        spec = json.loads((ROOT / "docs/openapi.v1.json").read_bytes())
        schema = spec["components"]["schemas"]["ProviderPacingMode"]
        wires = [mode["wire"] for mode in schema["x-orbis-modes"]]
        self.assertEqual(wires, schema["enum"])
        self.assertIn("never_hold_auto", wires)
        for path in PACING:
            body = (ROOT / path).read_text(encoding="utf-8")
            self.assertEqual(re.findall(r'"?wire"?: "(\w+)"', body), wires, path)
        literal = re.compile(r"""["'`]never_hold(?:_slow|_auto)?["'`]""")
        copies = set()
        for base, suffixes in (("rust/crates", {".rs"}), ("desktop/src", {".ts", ".tsx"}),
                               ("desktop/src-tauri/src", {".rs"}), ("mobile/src", {".ts", ".tsx"}),
                               ("web", {".js", ".html"})):
            for file in (ROOT / base).rglob("*"):
                path = file.relative_to(ROOT).as_posix()
                if (file.suffix not in suffixes or "/generated/" in path or "node_modules" in path
                        or re.search(r"(^|/|_)tests?(/|\.)|\.(test|spec)\.", path)):
                    continue
                source = file.read_text(encoding="utf-8", errors="replace")
                if file.suffix == ".rs":
                    source = re.split(r"#\[cfg\(test\)\]\s*mod \w+ \{", source, maxsplit=1)[0]
                if literal.search(source):
                    copies.add(path)
        self.assertEqual(copies, {"rust/crates/fw-contract/src/settings.rs"})

    def test_raw_literal_inventory(self):
        baseline = json.loads(BASELINE.read_bytes())
        current = inventory()
        self.assertFalse(additions(current, baseline), additions(current, baseline))
        self.assertEqual(current, baseline, "Retire stale raw literal allowances")
        previous = base_inventory(BASELINE, baseline, INITIAL_SHA256, require_base=True)
        if previous is not None:
            self.assertEqual(additions(baseline, previous), {})

    def test_no_live_alias_allowances_in_app_code(self):
        registry = json.loads((ROOT / "docs/api_sunset.json").read_bytes())
        live = {route["path"]: route["alias_of"] for route in registry["routes"]
                if route.get("successor_live", True)}
        for file, counts in json.loads(BASELINE.read_bytes()).items():
            if not file.startswith(("desktop/src/", "mobile/src/")):
                continue
            if "/__tests__/" in file or re.search(r"\.(test|spec)\.", file):
                continue
            for literal in counts:
                path = literal.partition("?")[0]
                for alias, successor in live.items():
                    if path == alias or (alias.endswith("/") and path.startswith(alias)):
                        self.fail(f"{file}: replace {literal} with {successor}")

    def test_scan_scope_and_prefixed_literals(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            files = ("web/index.html", "web/auth_gate.js", "web/assets/generated/custom.js",
                     "desktop/src/generated/custom.ts", "mobile/src/generated/custom.ts")
            for path in (*files, *CLIENTS, WEB):
                file = root / path
                file.parent.mkdir(parents=True, exist_ok=True)
                file.write_text('`prefix\n${base}/v1/threads/${id}/clear`; "http://host/api/items"', encoding="utf-8")
            self.assertEqual(inventory(root), {
                path: {"/v1/threads/${id}/clear": 1, "/api/items": 1} for path in files
            })

    def test_only_static_relative_module_specifiers_are_excluded(self):
        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = "mobile/src/example.tsx"
            file = root / path
            file.parent.mkdir(parents=True)
            file.write_text("""
                // Astral character before the module offsets: 🛰
                import type { DaemonClient } from '../api/daemonClient';
                import {
                    imageGroups, type Image
                } from /* source */ "../api/threadImages";
                import './api/setup';
                export type { Contract } from '../../api/contracts';
                export * as utils from './api/formatters';
                export { client } from './api/client'; fetch('./api/client');
                import remote from 'https://host/api/remote';
                import widget from './widget?url=/api/query';
                export * from '/api/absolute';
                import('../api/threadImages');
                require('../api/daemonClient');
                const fixture = '../api/daemonClient';
                const url = `${base}/api/threadImages`;
                // import type { Client } from '../api/daemonClient';
                /*
                export * from './api/client';
                */
                const sample = `
                import x from './api/sample';
                `;
            """, encoding="utf-8")
            self.assertEqual(inventory(root), {path: {
                "/api/client": 2, "/api/remote": 1, "/api/query": 1, "/api/absolute": 1,
                "/api/threadImages": 2, "/api/daemonClient": 3, "/api/sample": 1,
            }})

    def test_duplicate_replacement_and_removal(self):
        sample = """'/v1/a' "/v1/a" `/api/items/${id}`"""
        counts = Counter(m["route"] for m in LITERAL.finditer(sample))
        self.assertEqual(counts, {"/v1/a": 2, "/api/items/${id}": 1})
        prior = {"a.ts": {"/v1/a": 1, "/v1/b": 2}}
        self.assertEqual(additions({"a.ts": counts}, prior),
                         {"a.ts": {"/v1/a": 1, "/api/items/${id}": 1}})
        self.assertEqual(additions({"a.ts": {"/v1/b": 1}}, prior), {})
