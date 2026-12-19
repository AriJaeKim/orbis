"""Regenerate the v1 clients with python -I tools/generate_v1_clients.py."""
import argparse
import json
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parents[1]
V1_PREFIX = "/v1/"
HEADER = """// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
"""


def method_name(verb, path):
    return verb + "".join(part.capitalize() for part in re.split(r"[/_-]", path.removeprefix(V1_PREFIX).replace("{id}", "id").replace("{project_id}", "project_id")))


def operations(spec):
    result = {}
    for path, item in sorted(spec["paths"].items()):
        if not re.fullmatch(V1_PREFIX + r"[a-z0-9_-]+(?:/(?:[a-z0-9_-]+|\{id\}|\{project_id\}))*", path):
            raise ValueError(f"Unsupported route (check parameter encoding): {path}")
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
    if schema is True or schema == {}:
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


DELEGATION_TYPES = {
    "AuthorProvider", "DispatchTaskKind", "RiskLevel", "ScopeSize",
    "CapabilityGrant", "CheckStatus", "Delegate", "DelegateRequest", "DelegateResponse", "DelegateRouting",
    "DelegatesResponse", "ExecutionRole", "PeerReceipt", "PermissionMode", "ReceiptCheck", "ReceiptStatus",
    "ResultReceipt", "TaskBudget", "TaskConstraints", "TaskIsolation", "TaskKind", "TaskPacket",
    "TaskScope",
}


def contract_types(spec, routes):
    output = HEADER + 'import type * as Memory from "./v1-project-memory";\n'
    output += 'import type * as Delegation from "./v1-delegation";\n'
    output += 'import type * as Work from "./v1-work";\n'
    output += 'import type * as Onboarding from "./v1-onboarding";\n'
    output += 'import type * as Approvals from "./v1-approvals";\n'
    work = HEADER + 'import type { TaskPacket } from "./v1-delegation";\n'
    memory = delegation = onboarding = approvals = HEADER
    for name, schema in sorted(spec["components"]["schemas"].items()):
        definition = f"export type {name} = {ts_type(schema)};\n"
        if "ProjectMemory" in name:
            memory += definition
            output += f"export type {name} = Memory.{name};\n"
        elif name.startswith(("Approval", "Decision", "PendingApproval", "RuntimeRequest")):
            approvals += definition
            output += f"export type {name} = Approvals.{name};\n"
        elif name.startswith(("Doctor", "Pairing")):
            onboarding += definition
            output += f"export type {name} = Onboarding.{name};\n"
        elif name in DELEGATION_TYPES:
            delegation += definition
            output += f"export type {name} = Delegation.{name};\n"
        elif name.startswith(("AdHoc", "Backlog", "Prompt", "RagEngine", "Thread")) or "Schedule" in name or name in {
            "ActionsMode", "CloseBacklogRequest", "CloseStatus", "ExecutionMode", "ReceiptKind",
            "RunRoute", "TerminalReceipt",
        }:
            work += definition
            output += f"export type {name} = Work.{name};\n"
        else:
            output += definition
    requests, responses = {}, {}
    for name, (verb, path) in routes.items():
        operation = spec["paths"][path][verb.lower()]
        for table, part in ((requests, operation.get("requestBody", {})),
                            (responses, operation["responses"]["2XX"])):
            if "content" in part:
                table[name] = ts_type(part["content"]["application/json"]["schema"])
    for name, table in (("V1Requests", requests), ("V1Responses", responses)):
        output += f"\nexport type {name} = {{\n"
        output += "".join(f"  {op}: {value};\n" for op, value in table.items())
        output += "};\n"
    return output, memory, delegation, work, onboarding, approvals


def generate(root):
    spec = json.loads((ROOT / "docs/openapi.v1.json").read_bytes())
    routes = operations(spec)
    payloads, memory, delegation, work, onboarding, approvals = contract_types(spec, routes)
    entries = "".join(f'  {name}: "{path}",\n' for name, (_, path) in routes.items())
    shared = HEADER + "export const V1_ROUTES = Object.freeze({\n" + entries
    web = shared + """});

/**
 * @param {keyof typeof V1_ROUTES} operation
 * @param {string} [id] First path parameter
 * @param {string} [itemId] Optional second path parameter
 */
export function v1Route(operation, id, itemId) {
  /** @type {string} */
  let path = V1_ROUTES[operation];
  if (path.includes("{project_id}")) {
    if (!id || !/^[a-z0-9][a-z0-9_-]{0,63}$/.test(id)) throw new Error("Invalid project identifier");
    path = path.replace("{project_id}", id);
    id = itemId;
  }
  if (!path.includes("{id}")) return path;
  if (!id || !/^[a-zA-Z0-9_-]+$/.test(id)) throw new Error("Invalid resource identifier");
  return path.replace("{id}", id);
}
"""
    client = shared + """} as const);

// Callers own authentication, body encoding and runtime validation.
export type { V1Requests, V1Responses, ErrorEnvelope } from "./v1-contract";
type Request<M, P, T> = (method: M, path: P) => Promise<T>;

const bind = (path: string, id: string, project = false): string => {
  const valid = project ? /^[a-z0-9][a-z0-9_-]{0,63}$/ : /^[a-zA-Z0-9_-]+$/;
  if (!id || !valid.test(id)) throw new Error(project ? "Invalid project identifier" : "Invalid resource identifier");
  return path.replace(project ? "{project_id}" : "{id}", id);
};
export const V1_CLIENT = Object.freeze({
"""
    for name, (verb, path) in routes.items():
        if "{project_id}" in path or "{id}" in path:
            target = f"V1_ROUTES.{name}"
            parameters = ""
            if "{project_id}" in path:
                target = f"bind({target}, projectId, true)"
                parameters += ", projectId: string"
            if "{id}" in path:
                target = f"bind({target}, id)"
                parameters += ", id: string"
            client += (
                f'  async {name}<T>(request: Request<"{verb}", string, T>{parameters}) {{\n'
                f'    return request("{verb}", {target}); }},\n'
            )
            continue
        client += (
            f'  async {name}<T>(request: Request<"{verb}", typeof V1_ROUTES.{name}, T>) {{\n'
            f'    return request("{verb}", V1_ROUTES.{name}); }},\n'
        )
    client += "});\n"
    for target, content in (
        ("desktop/src/generated/v1-approvals.ts", approvals),
        ("mobile/src/generated/v1-approvals.ts", approvals),
        ("desktop/src/generated/v1-onboarding.ts", onboarding),
        ("mobile/src/generated/v1-onboarding.ts", onboarding),
        ("desktop/src/generated/v1-work.ts", work),
        ("mobile/src/generated/v1-work.ts", work),
        ("desktop/src/generated/v1-delegation.ts", delegation),
        ("mobile/src/generated/v1-delegation.ts", delegation),
        ("desktop/src/generated/v1-project-memory.ts", memory),
        ("mobile/src/generated/v1-project-memory.ts", memory),
        ("desktop/src/generated/v1-contract.ts", payloads),
        ("mobile/src/generated/v1-contract.ts", payloads),
        ("desktop/src/generated/v1-client.ts", client),
        ("mobile/src/generated/v1-client.ts", client),
        ("web/assets/generated/v1-routes.js", web),
    ):
        output = root / target
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_bytes(content.encode("utf-8"))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-root", type=Path, default=ROOT)
    generate(parser.parse_args().output_root)
