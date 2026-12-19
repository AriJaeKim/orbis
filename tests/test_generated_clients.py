"""Offline contract, generated export and raw route regression checks."""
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
    from tools.generate_v1_clients import method_name
    from tools.wiring_ratchet import base_inventory
finally:
    sys.path.pop(0)

CLIENTS = ("desktop/src/generated/v1-client.ts", "mobile/src/generated/v1-client.ts")
CONTRACTS = tuple(path.replace("v1-client", "v1-contract") for path in CLIENTS)
DELEGATION_TYPES = tuple(path.replace("v1-client", "v1-delegation") for path in CLIENTS)
WORK_TYPES = tuple(path.replace("v1-client", "v1-work") for path in CLIENTS)
MEMORY_TYPES = tuple(path.replace("v1-client", "v1-project-memory") for path in CLIENTS)
ONBOARDING_TYPES = tuple(path.replace("v1-client", "v1-onboarding") for path in CLIENTS)
APPROVAL_TYPES = tuple(path.replace("v1-client", "v1-approvals") for path in CLIENTS)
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
    "/v1/peers/pairing-code": {"POST"},
    "/v1/peers": {"GET", "POST"},
    "/v1/delegation/balance": {"GET"},
    "/v1/delegation/balance/policy": {"PUT"},
    "/v1/projects/{project_id}/memory": {"GET", "POST"},
    "/v1/projects/{project_id}/memory/{id}": {"PATCH", "DELETE"},
    "/v1/models/drift": {"GET"},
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
}


def inventory(root=ROOT):
    result = {}
    for folder in ("desktop/src", "mobile/src", "web"):
        for file in (root / folder).rglob("*"):
            path = file.relative_to(root).as_posix()
            if path in (*CLIENTS, WEB):
                continue
            if path != "web/index.html" and file.suffix.lower() not in {
                ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts",
            }:
                continue
            counts = Counter(m["route"] for m in LITERAL.finditer(file.read_text(encoding="utf-8")))
            if counts:
                result[path] = dict(counts)
    return result


def additions(current, previous):
    return {file: extra for file, counts in current.items()
            if (extra := Counter(counts) - Counter(previous.get(file, {})))}


def expected_routes():
    paths = json.loads((ROOT / "docs/openapi.v1.json").read_bytes())["paths"]
    return {method_name(verb, path):
            [verb.upper(), path] for path, item in paths.items() for verb in item
            if verb in "get put post delete options head patch trace".split()}


def bind_ids(path):
    if "{project_id}" in path:
        return path.replace("{project_id}", "apr-test").replace("{id}", "mem-test")
    return path.replace("{id}", "apr-test")


def node(script, source):
    return json.loads(subprocess.check_output(
        ["node", "--input-type=module", "-e", script], input=source, cwd=ROOT))


class GeneratedClients(unittest.TestCase):
    def test_audited_operations(self):
        routes = expected_routes().values()
        for path, methods in AUDITED_ROUTES.items():
            with self.subTest(path=path):
                self.assertEqual({verb for verb, route in routes if route == path}, methods)

    def test_byte_drift(self):
        with TemporaryDirectory() as tmp:
            subprocess.run([sys.executable, "-I", "tools/generate_v1_clients.py", "--output-root", tmp],
                           check=True, cwd=ROOT)
            for path in (*CLIENTS, *CONTRACTS, *WORK_TYPES, *MEMORY_TYPES, *DELEGATION_TYPES,
                         *ONBOARDING_TYPES, *APPROVAL_TYPES, WEB):
                with self.subTest(path=path):
                    self.assertEqual((ROOT / path).read_bytes(), (Path(tmp) / path).read_bytes())

    def test_web_exports(self):
        subprocess.run(["node", "--check", WEB], cwd=ROOT, check=True)
        result = node("""
            import {readFileSync} from 'node:fs';
            const mod = await import('data:text/javascript;base64,' + readFileSync(0).toString('base64'));
            const routes = mod.V1_ROUTES;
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
            methods = re.findall(r"^  async (\w+)<", source, re.M)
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
                examples.write_text(f'import type * as API from "{module}";\n' + """
                    const packet: API.TaskPacket = {version: 1, task_id: "test", objective: "check"};
                    const prompt: API.V1Requests["postPrompt"] = {prompt: "check", task_packet: packet};
                    const search: API.V1Requests["postRagThreadsSearch"] = {query: "check", limit: 5};
                    const engine: API.V1Requests["postRagEngine"] = {engine: "tree_index"};
                    const edit: API.V1Requests["patchThreadsId"] = {pinned: true};
                    const queue: API.V1Requests["postSchedulesIdRun"] = {};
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
                result = node("""
                    import {readFileSync} from 'node:fs';
                    const mod = await import('data:text/javascript;base64,' + readFileSync(0).toString('base64'));
                    const calls = {};
                    for (const [key, method] of Object.entries(mod.V1_CLIENT)) {
                        calls[key] = await method(async (verb, path) => [verb, path], "apr-test", "mem-test");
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
                    console.log(JSON.stringify([Object.keys(mod).sort(), calls]));
                """, compiled.read_bytes())
                dispatched = {key: [verb, bind_ids(route)]
                              for key, (verb, route) in expected_routes().items()}
                self.assertEqual(result, [["V1_CLIENT", "V1_ROUTES"], dispatched])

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

    def test_duplicate_replacement_and_removal(self):
        sample = """'/v1/a' "/v1/a" `/api/items/${id}`"""
        counts = Counter(m["route"] for m in LITERAL.finditer(sample))
        self.assertEqual(counts, {"/v1/a": 2, "/api/items/${id}": 1})
        prior = {"a.ts": {"/v1/a": 1, "/v1/b": 2}}
        self.assertEqual(additions({"a.ts": counts}, prior),
                         {"a.ts": {"/v1/a": 1, "/api/items/${id}": 1}})
        self.assertEqual(additions({"a.ts": {"/v1/b": 1}}, prior), {})
