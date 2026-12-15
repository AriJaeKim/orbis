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
    return verb + "".join(part.capitalize() for part in re.split(r"[/_-]", path.removeprefix(V1_PREFIX)))


def operations(spec):
    result = {}
    for path, item in sorted(spec["paths"].items()):
        if not re.fullmatch(V1_PREFIX + r"[a-z0-9_/-]+", path):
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


def generate(root):
    spec = json.loads((ROOT / "docs/openapi.v1.json").read_bytes())
    routes = operations(spec)
    entries = "".join(f'  {name}: "{path}",\n' for name, (_, path) in routes.items())
    shared = HEADER + "export const V1_ROUTES = Object.freeze({\n" + entries
    web = shared + """});

/** @param {keyof typeof V1_ROUTES} operation */
export function v1Route(operation) {
  return V1_ROUTES[operation];
}
"""
    client = shared + """} as const);

// The contract has no payload schemas. Callers own auth, body encoding and response validation.
type Request<M, P, T> = (method: M, path: P) => Promise<T>;

export const V1_CLIENT = Object.freeze({
"""
    for name, (verb, _) in routes.items():
        client += f'''  async {name}<T>(request: Request<"{verb}", typeof V1_ROUTES.{name}, T>) {{
    return request("{verb}", V1_ROUTES.{name});
  }},
'''
    client += "});\n"
    for target, content in (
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
