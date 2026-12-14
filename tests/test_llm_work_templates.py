"""Contract tests for the LLM work template spec and its JSON schema."""
import copy
import json
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
DOC = ROOT / "docs/LLM_WORK_TEMPLATES.md"
SCHEMA = ROOT / "docs/schemas/llm_work_templates.json"
PERMISSIVE = {"MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "CC0-1.0"}
REQUIRED = {
    "model_ingestion_profile": {"provider", "model", "family", "capabilities", "concurrency_cap",
                                "billing_class", "recommended_roles", "provenance"},
    "auto_delegation_brief": {"task_id", "role", "worktree_path", "branch", "base_sha", "owned_scope",
                              "invariants", "verification_gates", "done_criteria", "do_not_touch",
                              "output_contract"},
    "failover_handoff": {"active_orchestrator", "failover_reason", "quota_and_concurrency_caps",
                         "cross_family_review_rule", "open_prs", "staged_accepted_branches",
                         "in_flight_workers", "next_actions", "blockers"},
    "change_packet": {"summary", "risk_tier", "regression", "callers_checked", "unverified_scope",
                      "rollback_notes"},
    "blind_review_verdict": {"verdict", "reviewed_sha", "findings", "verified_safeguards",
                             "verification_limits"},
    "oss_harvest_proposal": {"proposals"},
}
PROPOSAL_FIELDS = {"source_url", "spdx_license", "attribution_required", "target_orbis_surface",
                   "estimated_roi", "risk"}


def load_schema():
    return json.loads(SCHEMA.read_text(encoding="utf-8"))


def examples():
    """Template id -> example parsed from the doc, in document order."""
    text = DOC.read_text(encoding="utf-8")
    found = {}
    for block in re.findall(r"```json\n(.*?)\n```", text, re.S):
        data = json.loads(block)
        found[data["template"]] = data
    return found


def kind(value):
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, int):
        return "integer"
    if isinstance(value, float):
        return "number"
    return {str: "string", list: "array", dict: "object"}[type(value)]


def errors(value, schema, root, path="$"):
    """Validate against the JSON Schema subset these templates use."""
    if "$ref" in schema:
        node = root
        for part in schema["$ref"][2:].split("/"):
            node = node[part]
        return errors(value, node, root, path)
    out = []
    if "const" in schema and value != schema["const"]:
        out.append(f"{path}: expected {schema['const']!r}")
    if "enum" in schema and value not in schema["enum"]:
        out.append(f"{path}: {value!r} not in enum")
    if "type" in schema:
        types = schema["type"] if isinstance(schema["type"], list) else [schema["type"]]
        actual = kind(value)
        if actual not in types and not (actual == "integer" and "number" in types):
            return out + [f"{path}: type {actual} not in {types}"]
    if isinstance(value, str):
        if len(value) < schema.get("minLength", 0) or len(value) > schema.get("maxLength", 10**9):
            out.append(f"{path}: length out of bounds")
        if "pattern" in schema and not re.search(schema["pattern"], value):
            out.append(f"{path}: pattern mismatch")
    if kind(value) in ("integer", "number"):
        if value < schema.get("minimum", value) or value > schema.get("maximum", value):
            out.append(f"{path}: out of range")
    if isinstance(value, list):
        if len(value) < schema.get("minItems", 0) or len(value) > schema.get("maxItems", 10**9):
            out.append(f"{path}: item count out of bounds")
        if schema.get("uniqueItems") and len({json.dumps(v, sort_keys=True) for v in value}) != len(value):
            out.append(f"{path}: duplicate items")
        for i, item in enumerate(value):
            out += errors(item, schema.get("items", {}), root, f"{path}[{i}]")
    if isinstance(value, dict):
        props = schema.get("properties", {})
        out += [f"{path}: missing {k}" for k in schema.get("required", []) if k not in value]
        if schema.get("additionalProperties") is False:
            out += [f"{path}: unknown {k}" for k in value if k not in props]
        for k, v in value.items():
            if k in props:
                out += errors(v, props[k], root, f"{path}.{k}")
    for sub in schema.get("allOf", []):
        out += errors(value, sub, root, path)
    if "if" in schema and not errors(value, schema["if"], root, path):
        out += errors(value, schema.get("then", {}), root, path)
    if "oneOf" in schema:
        matches = [s for s in schema["oneOf"] if not errors(value, s, root, path)]
        if len(matches) != 1:
            out.append(f"{path}: matches {len(matches)} oneOf branches")
    return out


class LlmWorkTemplateTests(unittest.TestCase):
    def setUp(self):
        self.schema = load_schema()
        self.examples = examples()

    def check(self, example):
        return errors(example, self.schema, self.schema)

    def test_schema_parses_and_registry_is_complete(self):
        registry = self.schema["x-registry"]
        self.assertEqual([r["number"] for r in registry], [1, 2, 3, 4, 5, 6])
        self.assertEqual({r["id"] for r in registry}, set(REQUIRED))
        self.assertEqual(set(self.schema["$defs"]), set(REQUIRED))
        for r in registry:
            self.assertIn(r["schema"], {f"#/$defs/{r['id']}"})
            self.assertEqual(self.schema["$defs"][r["id"]]["properties"]["template"]["const"], r["id"])

    def test_required_fields(self):
        for name, fields in REQUIRED.items():
            definition = self.schema["$defs"][name]
            self.assertTrue(fields <= set(definition["required"]), name)
            self.assertTrue({"template", "schema_version"} <= set(definition["required"]), name)
            self.assertIs(definition["additionalProperties"], False, name)
            self.assertTrue(set(definition["required"]) <= set(definition["properties"]), name)
        capabilities = self.schema["$defs"]["model_ingestion_profile"]["properties"]["capabilities"]
        self.assertEqual(set(capabilities["required"]), {
            "coding", "adversarial_review", "orchestration", "long_context_synthesis", "structured_tools"})
        proposal = self.schema["$defs"]["oss_harvest_proposal"]["properties"]["proposals"]
        self.assertEqual(set(proposal["items"]["required"]), PROPOSAL_FIELDS)

    def test_doc_examples_validate_one_per_template(self):
        self.assertEqual(set(self.examples), set(REQUIRED))
        for name, example in self.examples.items():
            self.assertEqual(self.check(example), [], name)
            for field in REQUIRED[name]:
                broken = copy.deepcopy(example)
                del broken[field]
                self.assertTrue(self.check(broken), f"{name} accepts missing {field}")
            extra = dict(example, surprise=1)
            self.assertTrue(self.check(extra), f"{name} accepts unknown field")

    def test_license_allowlist_is_strictly_permissive(self):
        proposal = self.schema["$defs"]["oss_harvest_proposal"]["properties"]["proposals"]
        self.assertEqual(set(proposal["items"]["properties"]["spdx_license"]["enum"]), PERMISSIVE)
        self.assertEqual(set(self.schema["x-license_allowlist"]), PERMISSIVE)
        self.assertEqual(proposal["maxItems"], 3)
        base = self.examples["oss_harvest_proposal"]
        for lic in ("GPL-3.0-only", "AGPL-3.0-only", "LGPL-2.1-only", "MPL-2.0", "NOASSERTION", "Unlicense", ""):
            bad = copy.deepcopy(base)
            bad["proposals"][0]["spdx_license"] = lic
            self.assertTrue(self.check(bad), lic)
        for lic in PERMISSIVE:
            ok = copy.deepcopy(base)
            ok["proposals"][0].update(spdx_license=lic, attribution_required=lic != "CC0-1.0")
            self.assertEqual(self.check(ok), [], lic)
        unattributed = copy.deepcopy(base)
        unattributed["proposals"][0]["attribution_required"] = False
        self.assertTrue(self.check(unattributed))
        many = copy.deepcopy(base)
        many["proposals"] *= 4
        self.assertTrue(self.check(many))
        http = copy.deepcopy(base)
        http["proposals"][0]["source_url"] = "http://example.com/x"
        self.assertTrue(self.check(http))

    def test_honesty_and_sha_rules(self):
        profile = self.examples["model_ingestion_profile"]
        faked = copy.deepcopy(profile)
        faked["provenance"] = "unknown"
        self.assertTrue(self.check(faked), "unknown provenance must not carry roles or capabilities")
        faked["recommended_roles"] = []
        faked["capabilities"] = dict.fromkeys(faked["capabilities"])
        self.assertEqual(self.check(faked), [])
        faked["provenance"] = "guessed"
        self.assertTrue(self.check(faked))

        change = self.examples["change_packet"]
        abbreviated = copy.deepcopy(change)
        abbreviated["regression"]["sha"] = change["regression"]["sha"][:7]
        self.assertTrue(self.check(abbreviated))
        risky = copy.deepcopy(change)
        risky["risk_tier"] = "high_risk"
        self.assertTrue(self.check(risky), "high_risk needs a blind review SHA")
        risky["blind_review_sha"] = change["regression"]["sha"]
        self.assertEqual(self.check(risky), [])

        verdict = self.examples["blind_review_verdict"]
        empty_revise = dict(copy.deepcopy(verdict), findings=[])
        self.assertTrue(self.check(empty_revise))
        accept = copy.deepcopy(verdict)
        accept["verdict"] = "ACCEPT"
        self.assertTrue(self.check(accept), "ACCEPT with a high finding")
        accept["findings"][0]["severity"] = "low"
        self.assertEqual(self.check(accept), [])
        accept["findings"][0]["file_line"] = "no-line-number"
        self.assertTrue(self.check(accept))

    def test_failover_handoff_is_bounded(self):
        handoff = self.examples["failover_handoff"]
        for field, limit in (("open_prs", 10), ("staged_accepted_branches", 6), ("in_flight_workers", 6),
                             ("next_actions", 5), ("blockers", 5)):
            bad = copy.deepcopy(handoff)
            bad[field] = [copy.deepcopy(handoff[field][0]) if handoff[field] else "x"] * (limit + 1)
            self.assertTrue(self.check(bad), field)
        # Rendered form: header-free, one line per field, at most 20 lines.
        self.assertLessEqual(len(self.schema["$defs"]["failover_handoff"]["properties"]) - 2, 20)

    def test_doc_headings_match_schema_registry(self):
        text = DOC.read_text(encoding="utf-8")
        headings = re.findall(r"^## (Template \d+: .+)$", text, re.M)
        self.assertEqual(headings, [r["heading"] for r in self.schema["x-registry"]])
        for r in self.schema["x-registry"]:
            self.assertEqual(r["heading"], f"Template {r['number']}: {r['title']}")
        # Each template section holds exactly one example for its own id.
        sections = re.split(r"^## Template \d+: .+$", text, flags=re.M)[1:]
        for registry, section in zip(self.schema["x-registry"], sections):
            blocks = re.findall(r"```json\n(.*?)\n```", section, re.S)
            self.assertEqual(len(blocks), 1, registry["id"])
            self.assertEqual(json.loads(blocks[0])["template"], registry["id"])

    def test_doc_documents_required_fields(self):
        text = DOC.read_text(encoding="utf-8")
        sections = re.split(r"^## Template \d+: .+$", text, flags=re.M)[1:]
        for (name, fields), section in zip(REQUIRED.items(), sections):
            for field in fields:
                self.assertIn(f"`{field}`", section, f"{name}: {field} undocumented")
        self.assertIn("Regression: PASS at <exact_full_sha> (<cmd>, <counts>)", text)
        self.assertIn("Callers checked:", text)


if __name__ == "__main__":
    unittest.main()
