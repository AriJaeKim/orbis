"""Regenerate the v1 clients with python -I tools/generate_v1_clients.py."""
import argparse
import json
from pathlib import Path
import re
import textwrap

ROOT = Path(__file__).resolve().parents[1]
V1_PREFIX = "/v1/"
HEADER = """// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
"""


def method_name(verb, path):
    bare = path.removeprefix(V1_PREFIX).replace("{", "").replace("}", "")
    return verb + "".join(part.capitalize() for part in re.split(r"[/_-]", bare))


def operations(spec):
    result = {}
    for path, item in sorted(spec["paths"].items()):
        if not re.fullmatch(V1_PREFIX + r"[a-z0-9_-]+(?:/(?:[a-z0-9_-]+|\{id\}|\{project_id\}|\{message_id\}|\{run\}))*", path):
            raise ValueError(f"Unsupported route (check parameter encoding): {path}")
        if "{message_id}" in path and path != "/v1/integrations/t3/threads/{id}/messages/{message_id}":
            raise ValueError(f"Unsupported message path: {path}")
        if "{run}" in path and path != "/v1/schedules/{id}/runs/{run}/artifact":
            raise ValueError(f"Unsupported run path: {path}")
        for verb in sorted(item):
            if verb in {"parameters", "summary", "description", "servers", "$ref"} or verb.startswith("x-"):
                continue
            if verb not in {"get", "put", "post", "delete", "options", "head", "patch", "trace"}:
                raise ValueError(f"Unexpected path item: {verb}")
            name = method_name(verb, path)
            if name in result:
                raise ValueError(f"Duplicate client method: {name}")
            result[name] = (verb.upper(), path)
    return result


def ts_type(schema):
    """Translate the JSON Schema subset emitted by fw-contract, failing on new constructs."""
    if schema is True or (isinstance(schema, dict) and schema.keys() <= {"description"}):
        return "unknown"
    if schema is False:
        return "never"
    if "$ref" in schema:
        prefix = "#/components/schemas/"
        if not schema["$ref"].startswith(prefix):
            raise ValueError(f"Unsupported reference: {schema}")
        return schema["$ref"][len(prefix):]
    if "const" in schema:
        return json.dumps(schema["const"])
    if "enum" in schema:
        return " | ".join(map(json.dumps, schema["enum"]))
    for union in ("oneOf", "anyOf"):
        if union in schema:
            return " | ".join(ts_type(item) for item in schema[union])
    kind = schema.get("type")
    if isinstance(kind, list):
        return " | ".join(ts_type(dict(schema, type=part)) for part in kind)
    if kind == "array":
        return f'Array<{ts_type(schema["items"])}>'
    if kind == "object":
        required = schema.get("required", [])
        fields = []
        for name, field in sorted(schema.get("properties", {}).items()):
            key = name if name.isidentifier() else json.dumps(name)
            optional = "" if name in required else "?"
            fields.append(f"  {key}{optional}: {ts_type(field)};\n")
        extra = schema.get("additionalProperties", False)
        if not fields:
            return f"Record<string, {ts_type(extra)}>"
        if extra is not False:
            fields.append(f"  [key: string]: {ts_type(extra)};\n")
        result = "{\n" + "".join(fields) + "}"
        minimum = schema.get("minProperties", 0)
        if minimum > len(required):
            if minimum != len(required) + 1 or extra is not False:
                raise ValueError(f"Unsupported property count: {schema}")
            choices = [f"{{ {json.dumps(key)}: {ts_type(field)} }}"
                       for key, field in sorted(schema["properties"].items()) if key not in required]
            result += " & (\n  " + "\n  | ".join(choices) + "\n)"
        return result
    if kind in ("integer", "number"):
        return "number"
    if kind in ("null", "string", "boolean"):
        return kind
    raise ValueError(f"Unsupported contract schema: {schema}")


HOOK_DOCTOR_TYPES = {
    "ClientHealth", "Finding", "Health", "HealthReport", "HookRepairRequest", "Issue",
    "RepairChange", "RepairError", "RepairReport", "Scope", "Unrepairable",
}

POOL_TYPES = {
    "ElasticPoolsReason", "EngineLimits", "HostGuard", "HostPlacement", "PoolHost", "ProjectPool",
    "ProjectPoolReason", "ProjectPoolStatus", "ProjectPoolsResponse", "RefillMode", "SlotRefill",
}

DELEGATION_TYPES = {
    "AuthorProvider", "DispatchTaskKind", "RiskLevel", "ScopeSize",
    "CapabilityGrant", "CheckStatus", "Delegate", "DelegateCheckpoint", "DelegateRequest", "DelegateResponse", "DelegateRouting",
    "DelegatesResponse", "ExecutionRole", "PeerReceipt", "PermissionMode", "ReceiptCheck", "ReceiptStatus",
    "ResultReceipt", "TaskBudget", "TaskConstraints", "TaskIsolation", "TaskKind", "TaskPacket",
    "TaskScope",
}

# Longer string unions are written one choice per line (file-size gate line limit).
MAX_ENUM_LINE = 200


def contract_types(spec, routes):
    output = ""
    exports = {}
    work = HEADER + 'import type { Delegate, TaskPacket } from "./v1-delegation";\n'
    threads = HEADER + 'import type { ThreadMessage, ThreadRecord } from "./v1-work";\n'
    mailbox = HEADER + 'import type { ErrorDetail } from "./v1-contract";\n'
    schedules = HEADER + 'import type { V1Queries } from "./v1-threads";\nimport type { ActionsMode } from "./v1-work";\n'
    memory = delegation = onboarding = approvals = lifecycle = pools = peers = HEADER
    backlog = HEADER + 'import type { BacklogItem } from "./v1-work";\n'
    for name, schema in sorted(spec["components"]["schemas"].items()):
        definition = f"export type {name} = {ts_type(schema)};\n"
        if "enum" in schema and len(definition) > MAX_ENUM_LINE:
            choices = "".join(f"\n  | {json.dumps(value)}" for value in schema["enum"])
            definition = f"export type {name} ={choices};\n"
        if "ProjectMemory" in name:
            memory += definition
            module = "v1-project-memory"
        elif name.startswith(("Approval", "Decision", "PendingApproval", "RuntimeRequest")):
            approvals += definition
            module = "v1-approvals"
        elif name in HOOK_DOCTOR_TYPES or name.startswith(("Doctor", "Pairing", "Efficiency", "Provider")) or name in {
            "AuthInitRequest", "AuthInitResponse", "AuthStatus", "LoginRequest", "PaceModel", "SessionResponse",
            "HealthResponse", "ReadyResponse",
        }:
            onboarding += definition
            module = "v1-onboarding"
        elif name in POOL_TYPES:
            pools += definition
            module = "v1-pools"
        elif re.match(r"(Claim|ClaimNext|Complete|Heartbeat|Release)BacklogRequest$"
                      r"|Backlog(Heartbeat|Lease)|SliceChild|SplitSlice", name):
            backlog += definition
            module = "v1-backlog"
        elif name in DELEGATION_TYPES:
            delegation += definition
            module = "v1-delegation"
        elif name.startswith(("Onboarding", "Peer")):
            peers += definition
            module = "v1-peers"
        elif name.startswith(("Message", "AckMessage", "PollMessages", "SendMessage", "RefusedMessage",
                              "Deliver", "DeadTarget", "LoopGuard")):
            mailbox += definition
            module = "v1-mailbox"
        elif name.startswith(("ThreadLifecycle", "ThreadContext", "Turn", "Dependency", "Settlement", "Preview", "HtmlPreview", "MediaProbe", "MediaKind", "WorkspaceFile", "Trace")):
            lifecycle += definition
            module = "v1-lifecycle"
        elif name.startswith(("T3", "Bookmark", "ClearThread",
                              "ThreadBookmark", "ThreadClearResponse", "ThreadAppend", "ThreadAssistant",
                              "ThreadReceipt", "ThreadSummary", "ThreadList", "ThreadOutput",
                              "ThreadInterrupt", "ThreadTool")):
            threads += definition
            module = "v1-threads"
        elif "Schedule" in name or name.startswith("Loop") or name in {"ExecutionMode", "NotepadEntry", "RunRoute"}:
            schedules += definition
            module = "v1-schedules"
        elif name.startswith(("AdHoc", "Backlog", "Prompt", "RagEngine", "Thread")) or name in {
            "ActionsMode", "BgeModelAvailability", "CloseBacklogRequest", "CloseStatus", "ExternalRagAdapter", "ExternalRagProbeResult",
            "ReceiptKind", "TerminalReceipt", "AutoClearTrigger", "TokenSource", "BindingPatch", "OverridePatch",
        }:
            work += definition
            module = "v1-work"
        else:
            output += definition
            continue
        exports.setdefault(module, []).append(name)
    requests, responses = {}, {}
    for name, (verb, path) in routes.items():
        operation = spec["paths"][path][verb.lower()]
        for table, part in ((requests, operation.get("requestBody", {})),
                            (responses, operation["responses"]["2XX"])):
            if "content" in part:
                content = part["content"]
                if "application/json" in content:
                    table[name] = ts_type(content["application/json"]["schema"])
                    if table is responses and "text/csv" in content:
                        table[name] += " | " + ts_type(content["text/csv"]["schema"])
                elif table is responses and set(content) == {"text/markdown"}:
                    table[name] = ts_type(content["text/markdown"]["schema"])
                elif table is responses and content and all(
                    (mime.startswith(("image/", "audio/", "video/")) or mime == "application/pdf")
                    and value["schema"].get("format") == "binary"
                    for mime, value in content.items()
                ):
                    table[name] = "Uint8Array"
                else:
                    raise ValueError(f"Unsupported media for {name}: {list(content)}")
    for name, table in (("V1Requests", requests), ("V1Responses", responses)):
        hygiene = [op for op in table if routes[op][1].startswith("/v1/hygiene/")]
        onboarding += f"export type Hygiene{name} = {{\n" + "".join(f"  {op}: {table.pop(op)};\n" for op in hygiene) + "};\n"
        output += f"\nexport type {name} = {{\n"
        output += "".join(f"  {op}: {value};\n" for op, value in table.items())
        output += f'}} & import("./v1-onboarding").Hygiene{name};\n'
    used = set(re.findall(r"\w+", output))
    declarations = []
    for module, names in sorted(exports.items()):
        for keyword, listed in (("import", [n for n in names if n in used]), ("export", names)):
            if listed:
                members = textwrap.fill(", ".join(listed), width=100, initial_indent="  ",
                                        subsequent_indent="  ", break_long_words=False)
                declarations.append(f'{keyword} type {{\n{members}\n}} from "./{module}";\n')
    return HEADER + "".join(declarations) + output, memory, delegation, work, onboarding, approvals, threads, mailbox, lifecycle, schedules, pools, backlog, peers

QUERY_PATHS = {
    ("GET", "/v1/peers"), ("GET", "/v1/analytics/fleet-scorecard"),
    ("GET", "/v1/analytics/export"), ("GET", "/v1/analytics/digest/weekly"),
    ("GET", "/v1/messages"), ("GET", "/v1/messages/deliveries"),
    ("GET", "/v1/threads"), ("GET", "/v1/threads/{id}"),
    ("GET", "/v1/integrations/t3/threads"), ("GET", "/v1/integrations/t3/threads/{id}"),
    ("GET", "/v1/integrations/t3/outputs"),
    ("DELETE", "/v1/schedules/{id}/notepad"),
}


def query_types(spec, routes):
    result = {}
    for name, (method, path) in routes.items():
        if (method, path) not in QUERY_PATHS:
            continue
        fields = [p for p in spec["paths"][path][method.lower()].get("parameters", []) if p["in"] == "query"]
        if fields:
            parts = [
                f'{p["name"]}{"" if p["required"] else "?"}: {ts_type(p["schema"])};' for p in fields
            ]
            value = "{ " + " ".join(parts) + " }"
            if len(name) + len(value) > 180:  # the file-size gate caps line length
                value = "{\n" + "".join(f"    {part}\n" for part in parts) + "  }"
            result[name] = value
    return result


def route_helpers(typescript):
    """Share URL encoding between browser JS and both TypeScript clients."""
    query = "Record<string, string | number | boolean | undefined>"
    signature = (
        f"export function withQuery(path: string, query?: {query})" if typescript else
        "/** @param {string} path @param {" + query + "} [query] */\nfunction withQuery(path, query)"
    )
    identifier = (
        "function t3Id(id: string, message = false)" if typescript else
        "/** @param {string | undefined} id */\nfunction t3Id(id, message = false)"
    )
    output_path = (
        "function threadOutputPath(path: string, id: string)" if typescript else
        "/** @param {string} path @param {string | undefined} id */\nfunction threadOutputPath(path, id)"
    )
    thread_key = (
        "function threadKey(id: string)" if typescript else
        "/** @param {string | undefined} id */\nfunction threadKey(id)"
    )
    return "\n" + signature + """ {
  const pairs = Object.entries(query ?? {}).filter(([, value]) => value !== undefined);
  if (!pairs.length) return path;
  return path + "?" + pairs.map(([key, value]) => encodeURIComponent(key) + "=" + encodeURIComponent(String(value))).join("&");
}
""" + output_path + """ {
  if (typeof id !== "string" || !id || id.length > 128 || id === "." || id.includes("..") || /[^a-zA-Z0-9:_.-]/.test(id))
    throw new Error("Invalid thread output identifier");
  return withQuery(path, { id });
}
""" + identifier + """ {
  const valid = message ? /^[a-zA-Z0-9](?:[a-zA-Z0-9:_.-]|%[0-9a-fA-F]{2})*$/ : /^[a-zA-Z0-9](?:[a-zA-Z0-9:_.-]|%3A)*$/;
  if (!id || id.length > (message ? 1024 : 256) || id.includes("..") || !valid.test(id)) throw new Error("Invalid T3 identifier");
  return encodeURIComponent(id);
}
""" + thread_key + """ {
  if (id?.startsWith("t3:") && !id.includes("%")) return "t3%3A" + t3Id(id.slice(3));
  if (!id || !/^(?:orbis:)?[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(id)) throw new Error("Invalid thread key");
  return encodeURIComponent(id);
}
"""


def pacing_modes(spec):
    """Pacing modes as a classic web script and a TypeScript module."""
    schema = spec["components"]["schemas"]["ProviderPacingMode"]
    modes = schema["x-orbis-modes"]
    if [mode["wire"] for mode in modes] != schema["enum"]:
        raise ValueError("x-orbis-modes does not match the ProviderPacingMode enum")
    rows = "".join(f"  {json.dumps(mode, ensure_ascii=False)},\n" for mode in modes)
    web = f"{HEADER}window.ORBIS_PACING_MODES = Object.freeze([\n{rows}].map(Object.freeze));\n"
    typescript = (
        f"{HEADER}export const PACING_MODE_CATALOG = [\n{rows}] as const;\n\n"
        'export type PacingMode = (typeof PACING_MODE_CATALOG)[number]["wire"];\n'
    )
    return web, typescript


def generate(root, *, check=False):
    spec = json.loads((ROOT / "docs/openapi.v1.json").read_bytes())
    routes = operations(spec)
    (payloads, memory, delegation, work, onboarding, approvals, threads, mailbox, lifecycle,
     schedules, pools, backlog, peers) = contract_types(spec, routes)
    queries = query_types(spec, routes)
    entries = "".join(f'  {name}: "{path}",\n' for name, (_, path) in routes.items())
    shared = HEADER + "export const V1_ROUTES = Object.freeze({\n" + entries
    web = shared + "});\n" + route_helpers(False) + """
/**
 * @param {keyof typeof V1_ROUTES} operation
 * @param {string} [id] First path parameter, required thread output ID or media or workspace file path
 * @param {string} [itemId] Optional second path parameter
 * @param {Record<string, string | number | boolean | undefined>} [query] Optional paging parameters
 */
export function v1Route(operation, id, itemId, query) {
  /** @type {string} */
  let path = V1_ROUTES[operation];
  if (operation === "getThreadOutput") return threadOutputPath(path, id);
  if (operation === "getMediaLocal" || operation === "getMediaProbe" || operation === "getWorkspaceFile") {
    if (!id) throw new Error(operation === "getWorkspaceFile" ? "Missing workspace path" : "Missing media path");
    if (operation === "getWorkspaceFile") return withQuery(path, { path: id, root: query?.root });
    return withQuery(path, { path: id, download: operation === "getMediaLocal" ? query?.download : undefined });
  }
  if (path === V1_ROUTES.getThreadsIdProfile || path === V1_ROUTES.getThreadsIdHealth
      || path === V1_ROUTES.getThreadsIdBookmark || path === V1_ROUTES.postThreadsIdRestore
      || path === V1_ROUTES.postThreadsIdLifecycleEvaluate || path === V1_ROUTES.postThreadsIdContext)
    return path.replace("{id}", threadKey(id));
  if (path.startsWith("/v1/integrations/t3/threads/")) {
    path = path.replace("{id}", t3Id(id));
    if (path.includes("{message_id}")) path = path.replace("{message_id}", t3Id(itemId, true));
    return withQuery(path, query);
  }
  if (path.includes("{project_id}")) {
    if (!id || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(id)) throw new Error("Invalid project identifier");
    path = path.replace("{project_id}", id);
    id = itemId;
  }
  if (!path.includes("{id}")) return withQuery(path, query);
  if (!id || !/^[a-zA-Z0-9_-]+$/.test(id)) throw new Error("Invalid resource identifier");
  path = path.replace("{id}", id);
  if (path.includes("{run}")) {
    if (!itemId || !/^[a-zA-Z0-9_-]+$/.test(itemId)) throw new Error("Invalid resource identifier");
    path = path.replace("{run}", itemId);
  }
  return withQuery(path, query);
}
"""
    client = HEADER + "".join(f'import {{ {name}Client }} from "./v1-{module}";\n' for name, module in (
        ("onboarding", "onboarding"), ("authoring", "authoring"), ("backlog", "backlog"), ("schedule", "schedules")))
    client += 'import { threadClient, withQuery, type V1Queries } from "./v1-threads";\n'
    client += 'export type { V1Queries } from "./v1-threads";\n'
    client += shared.removeprefix(HEADER) + """} as const);
// Callers own authentication, body encoding and runtime validation.
export type { V1Requests, V1Responses, ErrorEnvelope } from "./v1-contract";
type Request<M, P, T> = (method: M, path: P) => Promise<T>;

const bind = (path: string, id: string, project = false): string => {
  const valid = project ? /^[a-z0-9][a-z0-9_-]{0,63}$/ : /^[a-zA-Z0-9_-]+$/;
  if (!id || !valid.test(id)) throw new Error(project ? "Invalid project identifier" : "Invalid resource identifier");
  return path.replace(project ? "{project_id}" : "{id}", id);
};
"""
    threads += "\nexport type V1Queries = {\n" + "".join(
        f"  {name}: {value};\n" for name, value in queries.items()
    ) + "};\n"
    def client_header(name, params=""):
        return f"""type Request<M, P, T> = (method: M, path: P) => Promise<T>;
export function {name}Client(V1_ROUTES: typeof import("./v1-client").V1_ROUTES{params}) {{
  return {{
"""
    bind = ", bind: (path: string, id: string) => string"
    threads += route_helpers(True) + "\n" + client_header("thread", bind)
    onboarding += "\n" + client_header("onboarding")
    backlog += "\n" + client_header("backlog", bind)
    authoring = HEADER + client_header("authoring", ",\n  bind: (path: string, id: string, project?: boolean) => string")
    schedules += """
type Query = Record<string, string | number | boolean | undefined>;
type Request<M, P, T> = (method: M, path: P) => Promise<T>;
export function scheduleClient(
  V1_ROUTES: typeof import("./v1-client").V1_ROUTES,
  bind: (path: string, id: string) => string,
  withQuery: (path: string, query?: Query) => string,
) {
  return {
"""
    client += """export const V1_CLIENT = Object.freeze({
  ...threadClient(V1_ROUTES, bind),
  ...onboardingClient(V1_ROUTES),
  ...scheduleClient(V1_ROUTES, bind, withQuery),
  ...authoringClient(V1_ROUTES, bind),
  ...backlogClient(V1_ROUTES, bind),
"""
    for name, (verb, path) in routes.items():
        target = f"V1_ROUTES.{name}"
        parameters = ""
        if "{project_id}" in path:
            target = f"bind({target}, projectId, true)"
            parameters += ", projectId: string"
        profile = path in {f"/v1/threads/{{id}}/{leaf}" for leaf in (
            "profile", "health", "bookmark", "restore", "context", "lifecycle/evaluate")}
        if "{id}" in path:
            if profile:
                target += '.replace("{id}", threadKey(id))'
            elif path.startswith("/v1/integrations/t3/threads/"):
                target += '.replace("{id}", t3Id(id))'
            else:
                target = f"bind({target}, id)"
            parameters += ", id: string"
        if "{run}" in path:
            target += '.replace("{run}", bind("{id}", runId))'
            parameters += ", runId: string"
        if "{message_id}" in path:
            target += '.replace("{message_id}", t3Id(messageId, true))'
            parameters += ", messageId: string"
        guard = ""
        if name in {"getMediaLocal", "getMediaProbe", "getWorkspaceFile"}:
            parameters += ", path: string"
            guard = '    if (!path) throw new Error("Missing media path");\n'
            if name == "getWorkspaceFile":
                guard = '    if (!path) throw new Error("Missing workspace path");\n'
                parameters += ", root?: string"
                target = f"withQuery({target}, {{ path, root }})"
            elif name == "getMediaLocal":
                parameters += ", download?: 1"
                target = f"withQuery({target}, {{ path, download }})"
            else:
                target = f"withQuery({target}, {{ path }})"
        elif name == "getThreadOutput":
            parameters += ", id: string"
            target = f"threadOutputPath({target}, id)"
        elif name in queries:
            target = f"withQuery({target}, query)"
            parameters += f', query?: V1Queries["{name}"]'
        path_type = "string" if parameters else f"typeof V1_ROUTES.{name}"
        method = (
            f'  async {name}<T>(request: Request<"{verb}", {path_type}, T>{parameters}) {{\n'
            f'{guard}    return request("{verb}", {target}); }},\n'
        )
        if path.startswith("/v1/analytics/"):
            client += method
            continue
        if name in queries and "{id}" not in path:
            # Keep callbacks constrained to the literal path usable for unpaged calls.
            method = (
                f'  async {name}<T>(...args: [request: Request<"{verb}", typeof V1_ROUTES.{name}, T>] |\n'
                f'    [request: Request<"{verb}", string, T>, query: V1Queries["{name}"] | undefined]) {{\n'
                f'    if (args.length === 1) return args[0]("{verb}", V1_ROUTES.{name});\n'
                f'    return args[0]("{verb}", withQuery(V1_ROUTES.{name}, args[1])); }},\n'
            )
        if path.startswith("/v1/schedules"):
            schedules += "".join("  " + line for line in method.splitlines(keepends=True))
        elif (profile or name in queries or path.startswith(
                    ("/v1/messages", "/v1/pack", "/v1/threads", "/v1/integrations/t3/threads"))
                or name in {"getMediaLocal", "getMediaProbe", "getWorkspaceFile", "getThreadOutput"}):
            threads += "".join("  " + line for line in method.splitlines(keepends=True))
        elif (path.startswith(("/v1/auth/", "/v1/hygiene/", "/v1/peers/identity", "/v1/token-efficiency/", "/v1/hooks/", "/v1/pairing/", "/v1/updater/"))
                or path in {"/v1/cutover/readiness", "/v1/doctor", "/v1/estop", "/v1/peers/estop", "/v1/standalone/cutover"}):
            onboarding += "".join("  " + line for line in method.splitlines(keepends=True))
        # Desktop calls the list, bookmark and release routes, so they stay in v1-client.ts for the caller scan.
        elif path.startswith("/v1/backlog") and name != "getBacklog" and not path.endswith(("/bookmarks", "/release")):
            backlog += "".join("  " + line for line in method.splitlines(keepends=True))
        # The caller scan reads only v1-client.ts, so keep methods that desktop views call there.
        elif path.startswith(("/v1/agent-rules", "/v1/cores", "/v1/custom-scripts", "/v1/feature-requests", "/v1/harnesses", "/v1/license",
                              "/v1/local-llm", "/v1/memory-files", "/v1/merge-train",
                              "/v1/preview/", "/v1/projects", "/v1/prompt", "/v1/prs", "/v1/ready", "/v1/skills", "/v1/traces", "/v1/x-watch")) or path.endswith(("/check", "/respond")):
            authoring += "".join("  " + line for line in method.splitlines(keepends=True))
        else:
            client += method
    onboarding, schedules, threads, authoring, backlog = (
        text + "  };\n}\n" for text in (onboarding, schedules, threads, authoring, backlog))
    client += "});\n"
    pacing_web, pacing_ts = pacing_modes(spec)
    modules = {
        "pacing-modes": pacing_ts, "v1-mailbox": mailbox, "v1-threads": threads,
        "v1-approvals": approvals, "v1-onboarding": onboarding, "v1-lifecycle": lifecycle,
        "v1-schedules": schedules, "v1-work": work, "v1-delegation": delegation,
        "v1-pools": pools, "v1-project-memory": memory, "v1-contract": payloads,
        "v1-authoring": authoring, "v1-backlog": backlog, "v1-peers": peers, "v1-client": client,
    }
    targets = {f"{app}/src/generated/{name}.ts": text for name, text in modules.items() for app in ("desktop", "mobile")}
    targets["web/assets/generated/pacing-modes.js"] = pacing_web
    targets["web/assets/generated/v1-routes.js"] = web
    for target, content in targets.items():
        output = root / target
        data = content.encode("utf-8")
        if check:
            if not output.is_file() or output.read_bytes() != data:
                raise SystemExit(f"Generated client out of date: {target}")
        else:
            output.parent.mkdir(parents=True, exist_ok=True)
            output.write_bytes(data)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-root", type=Path, default=ROOT)
    parser.add_argument("--check", action="store_true", help="Fail on missing or stale clients without writing files")
    args = parser.parse_args()
    generate(args.output_root, check=args.check)
