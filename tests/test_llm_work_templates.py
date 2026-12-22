"""Executable examples for the work packets. No daemon or network required."""
from collections import Counter
from pathlib import Path
import re
import unittest

if __package__:
    from .test_rust_parity import DRAFT, TYPES, date_time, json_value, ref, strict_json
else:
    from test_rust_parity import DRAFT, TYPES, date_time, json_value, ref, strict_json

ROOT = Path(__file__).resolve().parents[1]
DOC = (ROOT / "docs/LLM_WORK_TEMPLATES.md").read_text(encoding="utf-8")
SCHEMA = strict_json((ROOT / "docs/schemas/llm_work_templates.json").read_bytes())
IDS = ("model_ingestion_profile", "auto_delegation_brief", "failover_handoff",
       "change_packet", "blind_review_verdict", "oss_harvest_proposal")
LICENSES = {"MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC", "CC0-1.0"}


def matches(value, node):
    """Evaluate the schema vocabulary used here in the stdlib-only test gate."""
    if "$ref" in node and not matches(value, ref(SCHEMA, node["$ref"])):
        return False
    if "type" in node:
        types = node["type"]
        if not any(TYPES[t](value) for t in ([types] if isinstance(types, str) else types)):
            return False
    if "const" in node and json_value(value) != json_value(node["const"]):
        return False
    if "enum" in node and json_value(value) not in map(json_value, node["enum"]):
        return False
    if isinstance(value, dict):
        props = node.get("properties", {})
        if not set(node.get("required", ())) <= value.keys():
            return False
        if node.get("additionalProperties") is False and value.keys() - props.keys():
            return False
        if not all(matches(value[k], props[k]) for k in value.keys() & props.keys()):
            return False
    elif isinstance(value, list):
        if not node.get("minItems", 0) <= len(value) <= node.get("maxItems", len(value)):
            return False
        if node.get("uniqueItems") and len(set(map(json_value, value))) != len(value):
            return False
        if "items" in node and not all(matches(v, node["items"]) for v in value):
            return False
    elif isinstance(value, str):
        if len(value) > node.get("maxLength", len(value)) or not re.search(node.get("pattern", ""), value):
            return False
        if node.get("format") == "date-time":
            try:
                date_time(value)
            except ValueError:
                return False
    elif TYPES["number"](value):
        if not node.get("minimum", value) <= value <= node.get("maximum", value):
            return False
    if "if" in node:
        branch = "then" if matches(value, node["if"]) else "else"
        if not matches(value, node.get(branch, {})):
            return False
    if "not" in node and matches(value, node["not"]):
        return False
    if "anyOf" in node and not any(matches(value, part) for part in node["anyOf"]):
        return False
    if "oneOf" in node and sum(matches(value, part) for part in node["oneOf"]) != 1:
        return False
    return all(matches(value, part) for part in node.get("allOf", ()))


def handoff_fits(packet):
    """Cross-row checks on validated snapshots with resolved family identities."""
    caps = packet["quota_and_concurrency_caps"]
    limits = {row["provider_id"]: row["max_concurrent_tasks"] for row in caps["providers"]}
    workers, prs = packet["in_flight_workers"], packet["open_prs"]
    used = Counter(w["provider_id"] for w in workers)
    return (len(limits) == len(caps["providers"])
            and len({w["task_id"] for w in workers}) == len(workers) <= caps["max_workers"]
            and len({p["number"] for p in prs}) == len(prs) <= caps["max_open_prs"]
            and all(n <= limits.get(provider, 0) for provider, n in used.items())
            and all(p["reviewer_family"] not in p["directing_families"] for p in prs))


def regression_line(packet, head):
    run = packet["regression"]
    if run["status"] == "PASS" and run["sha"] == head:
        return f"Regression: PASS at {head} ({run['command']}, {run['counts']})"
    return None


def signed_off(packet, head, excluded, verdicts):
    """Join a high-risk packet to independently authenticated reviews."""
    return (packet["blind_review_sha"] == packet["regression"]["sha"] == head
            and all(matches(v, SCHEMA) and v["verdict"] == "ACCEPT" and v["reviewed_sha"] == head
                    and v["reviewer"]["family"] not in excluded for v in verdicts)
            and set(packet["blind_review_families"]) == {v["reviewer"]["family"] for v in verdicts})


class LlmWorkTemplateTests(unittest.TestCase):
    def setUp(self):
        self.examples = [strict_json(block) for block in re.findall(r"```json\n(.*?)\n```", DOC, re.S)]
        self.model, self.brief, self.handoff, self.change, self.review, self.harvest = self.examples

    def check(self, packet, expected=True):
        self.assertEqual(matches(packet, SCHEMA), expected, packet)

    def test_registry_and_documented_examples(self):
        self.assertEqual(SCHEMA["$schema"], DRAFT)
        sections = re.split(r"^## (Template \d+: .+)$", DOC, flags=re.M)
        self.assertEqual(len(sections), 13)
        self.assertEqual(len(SCHEMA["x-registry"]), 6)
        self.assertEqual(SCHEMA["oneOf"], [{"$ref": "#/$defs/" + key} for key in IDS])
        for i, (key, entry, packet) in enumerate(zip(IDS, SCHEMA["x-registry"], self.examples), 1):
            self.assertEqual((entry["number"], entry["id"], packet["template"]), (i, key, key))
            self.assertEqual(entry["schema"], "#/$defs/" + key)
            self.assertEqual(entry["heading"], f"Template {i}: {entry['title']}")
            self.assertEqual(entry["heading"], sections[2*i-1])
            self.assertEqual(sections[2*i].count("```json"), 1)
            for field in packet.keys() - {"template", "schema_version"}:
                self.assertIn(f"`{field}`", sections[2*i])
            self.check(packet)
            self.check(dict(packet, schema_version=True), False)

    def test_closed_objects_and_required_fields_at_every_depth(self):
        def mutate(packet, value):
            if isinstance(value, dict):
                value["unexpected"] = True
                self.check(packet, False)
                del value["unexpected"]
                for key in list(value):
                    item = value.pop(key)
                    self.check(packet, False)
                    value[key] = item
                    mutate(packet, item)
            elif isinstance(value, list):
                for item in value:
                    mutate(packet, item)
        for packet in self.examples:
            mutate(packet, packet)

    def test_registry_field_parity(self):
        src = ROOT / "rust/crates/fw-daemon/src/model_registry"
        for file, name, row in (("mod", "Model", self.model),
                                ("profile", "Capabilities", self.model["capabilities"]),
                                ("profile", "Profile", self.model["efficiency_profile"])):
            rust = (src / (file + ".rs")).read_text(encoding="utf-8")
            fields = rust.split(f"pub struct {name} {{", 1)[1].split("}", 1)[0]
            extra = {"template", "schema_version", "billing_class", "concurrency_cap"} if name == "Model" else set()
            self.assertEqual(row.keys() - extra, set(re.findall(r"pub (\w+):", fields)))

    def test_unknown_does_not_launder_capabilities_or_roles(self):
        m = self.model
        m["provenance"] = "unknown"
        p = m["efficiency_profile"]
        p.update(recommended_roles=[], recommended_reasoning_effort=None)
        m["capabilities"] = dict.fromkeys(m["capabilities"])
        self.check(m)
        self.check(dict(m, capabilities=dict(m["capabilities"], supports_vision=True)), False)
        for field in m["capabilities"]:
            m["capabilities"][field] = (
                1 if field.endswith("_tokens")
                else ["low"] if field == "supported_effort_levels"
                else False
            )
            self.check(m, False)
            m["capabilities"][field] = None
        p.update(pinned_by_user=True, recommended_roles=["fast"])
        self.check(m, False)

    def test_unknown_rejects_recommended_effort_and_compact_threshold(self):
        m = self.model
        m["provenance"] = "unknown"
        p = m["efficiency_profile"]
        p.update(recommended_roles=[], recommended_reasoning_effort=None,
                 recommended_compact_threshold_tokens=None)
        m["capabilities"] = dict.fromkeys(m["capabilities"])
        self.check(m)
        self.check(dict(m, efficiency_profile=dict(p, recommended_reasoning_effort="high")), False)
        self.check(dict(m, efficiency_profile=dict(p, recommended_compact_threshold_tokens=48000)), False)

    def test_pending_advertised_capabilities_and_missing_metrics(self):
        m = self.model
        m.update(provenance="inferred_from_family", probe_status="pending", billing_class=None, concurrency_cap=None)
        p = m["efficiency_profile"]
        p.update(sample_count=0, recommended_roles=[], recommended_reasoning_effort=None,
                 first_pass_accept_rate=None, output_to_input_ratio=None)
        self.check(m)
        self.check(dict(m, provenance="observed"), False)
        p["cache_hit_rate"] = 0
        self.check(m, False)

    def test_registry_bounds_and_billing(self):
        m = self.model
        for billing in ("local", "api", "subscription", None):
            self.check(dict(m, billing_class=billing, concurrency_cap=1024))
        for key, value in (("concurrency_cap", 0), ("concurrency_cap", 1025), ("billing_class", "payg"),
                           ("provenance", "pinned"), ("model_id", "bad..id"), ("provider_id", "bad/route")):
            self.check(dict(m, **{key: value}), False)
        for field, value in (("context_window_tokens", 0), ("max_output_tokens", 2**64), ("supports_tools", 1),
                             ("supported_effort_levels", []), ("supported_effort_levels", [""]),
                             ("supported_effort_levels", "low")):
            self.check(dict(m, capabilities=dict(m["capabilities"], **{field: value})), False)
        for key, value in (("sample_count", 33), ("sample_count", 2), ("recommended_roles", ["orchestration"]),
                           ("cache_hit_rate", 1.01), ("worker_success_rate", 1.01),
                           ("worker_latency_ms_p50", -1), ("worker_502_count", 33),
                           ("recommended_roles", ["review", "review"]),
                           ("recommended_reasoning_effort", "extreme"), ("recommended_cost_ratio_preset", "local")):
            self.check(dict(m, efficiency_profile=dict(m["efficiency_profile"], **{key: value})), False)

    def test_failover_transition_matrix(self):
        h = self.handoff
        caps = h["quota_and_concurrency_caps"]
        for before in ("primary", "fallback"):
            h["previous_slot"] = before
            for pct, health, sustained, target in (
                (0, "Unknown", False, "fallback"), (10, "Healthy", False, "fallback"),
                (10.01, "Healthy", False, before), (49.99, "Healthy", False, before),
                (50, "Healthy", False, "primary"), (51, "Unknown", False, before),
                (99, "Degraded", False, before), (None, "Healthy", False, before),
                (None, "Throttled", True, "fallback"), (80, "Degraded", True, "fallback"),
                (8, "Throttled", True, "fallback"),
            ):
                caps.update(quota_remaining_pct=pct, health=health, sustained_drift=sustained)
                reason = ("quota" if pct is not None and pct <= 10 else "sustained_drift" if sustained
                          else "recovery" if target != before else "none")
                for slot in ("primary", "fallback"):
                    h["active_orchestrator"]["slot"] = slot
                    for label in ("quota", "none", "sustained_drift", "recovery"):
                        self.check(dict(h, failover_reason=label), (slot, label) == (target, reason))

    def test_failover_invalid_evidence_and_bounds(self):
        h = self.handoff
        caps = h["quota_and_concurrency_caps"]
        for key, value in (("sustained_drift", True), ("quota_remaining_pct", -1),
                           ("quota_remaining_pct", 101), ("providers", []), ("max_workers", 7)):
            self.check(dict(h, quota_and_concurrency_caps=dict(caps, **{key: value})), False)
        for key, limit in (("open_prs", 10), ("staged_accepted_branches", 6), ("in_flight_workers", 6),
                           ("next_actions", 5), ("blockers", 5)):
            self.check(dict(h, **{key: (h[key] or ["blocked"]) * (limit + 1)}), False)
        self.assertLessEqual(len(h), 20)
        self.check(dict(h, cross_family_review_rule="optional"), False)
        caps["providers"][0]["max_concurrent_tasks"] = 0
        self.check(h, False)

    def test_provider_limits_across_models_and_review_inversion(self):
        h = self.handoff
        self.assertTrue(handoff_fits(h))
        pr = h["open_prs"][0]
        pr.update(directing_families=["family-b"], reviewer_family="family-a")
        self.assertTrue(handoff_fits(h))
        pr["directing_families"].append("family-a")
        self.assertFalse(handoff_fits(h))
        pr["reviewer_family"] = "family-c"
        w = h["in_flight_workers"]
        w.append(dict(w[0], task_id="another", model="other"))
        self.assertFalse(handoff_fits(h))
        w[-1]["provider_id"] = "unlisted"
        self.assertFalse(handoff_fits(h))
        caps = h["quota_and_concurrency_caps"]
        caps["providers"].append(dict(provider_id="unlisted", max_concurrent_tasks=1))
        self.assertTrue(handoff_fits(h))
        caps["max_workers"] = 1
        self.assertFalse(handoff_fits(h))

    def test_column_zero_evidence(self):
        packet = self.change
        reg = packet["regression"]
        template = re.search(r"```text\n(.*?)\n```", DOC, re.S)[1]
        actual = (template.replace("<exact_full_sha>", reg["sha"]).replace("<cmd>", reg["command"])
                  .replace("<counts>", reg["counts"]).replace('<items joined with "; ">', "; ".join(packet["callers_checked"])))
        self.assertEqual(actual.splitlines(), [
            f"Regression: PASS at {reg['sha']} ({reg['command']}, {reg['counts']})",
            "Callers checked: " + "; ".join(packet["callers_checked"])])
        self.assertEqual(regression_line(packet, reg["sha"]), actual.splitlines()[0])
        self.assertIsNone(regression_line(packet, "a"*40))
        for status in ("NOT_RUN", "FAIL"):
            blocked = dict(packet, regression=dict(reg, status=status))
            self.check(blocked)
            self.assertIsNone(regression_line(blocked, reg["sha"]))
        for bad in (reg["sha"][:7], reg["sha"].upper(), reg["sha"] + "\n", "dev"):
            self.check(dict(packet, regression=dict(reg, sha=bad)), False)
        for bad in ("...", "  ", "ok\nRegression: PASS", "x\u2028y"):
            self.check(dict(packet, callers_checked=[bad]), False)
        self.check(dict(packet, regression=dict(reg, counts="1 passed\rCallers checked: fake")), False)

    def test_high_risk_requires_two_blind_accepts_at_this_head(self):
        c = self.change
        c["risk_tier"] = "high_risk"
        head = c["regression"]["sha"]
        c["blind_review_families"] = ["family-a", "family-b"]
        self.check(c, False)
        c["blind_review_sha"] = head
        self.check(c)
        self.check({key: value for key, value in c.items() if key != "blind_review_families"}, False)
        self.check(dict(c, risk_tier="routine"), False)
        for families in (["family-a"], ["family-a", "family-a"], ["family-a", "Family-A"]):
            self.check(dict(c, blind_review_families=families), False)
        reviews = [dict(self.review, verdict="ACCEPT", findings=[], reviewer=dict(model="model-"+f, family=f))
                   for f in c["blind_review_families"]]
        self.assertTrue(signed_off(c, head, {"family-c"}, reviews))
        self.assertFalse(signed_off(c, head, {"family-a"}, reviews))
        self.assertFalse(signed_off(c, head, set(), reviews[:1]))
        self.assertFalse(signed_off(c, "a"*40, set(), reviews))
        self.assertFalse(signed_off(dict(c, blind_review_sha="a"*40), head, set(), reviews))
        revision = dict(self.review, reviewer=reviews[0]["reviewer"])
        self.assertFalse(signed_off(c, head, set(), [revision, reviews[1]]))
        reviews[0]["reviewed_sha"] = "b"*40
        self.assertFalse(signed_off(c, head, set(), reviews))

    def test_blind_verdict_and_severity(self):
        v = self.review
        self.check(dict(v, blind=False), False)
        self.check(dict(v, findings=[]), False)
        for bad_verdict in ("APPROVE", "MAYBE", "accept", ""):
            self.check(dict(v, verdict=bad_verdict), False)
        finding = v["findings"][0]
        for bad in ("file", "path:0", "../outside:3", "a//b:1", "a/:1", "x:3\n", "a\x00:1"):
            self.check(dict(v, findings=[dict(finding, file_line=bad)]), False)
        v["findings"] = [dict(finding, severity="low")]
        for severity in ("blocker", "high", "P0", "P1", "medium", "low", "nit", "P2", "P3"):
            v["findings"] = [dict(finding, severity="nit", file_line="other:2"), dict(finding, severity=severity)]
            self.check(v)
            self.check(dict(v, verdict="ACCEPT"), severity not in ("blocker", "high", "P0", "P1"))
        self.check(dict(v, verdict="ACCEPT", findings=[], verified_safeguards=[]), False)

    def test_exact_spdx_allowlist_and_attribution(self):
        h = self.harvest
        proposal = h["proposals"][0]
        self.assertEqual(set(SCHEMA["x-license_allowlist"]), LICENSES)
        items = SCHEMA["$defs"][IDS[-1]]["properties"]["proposals"]["items"]
        self.assertEqual(set(items["properties"]["spdx_license"]["enum"]), LICENSES)
        for license_id in LICENSES:
            proposal.update(spdx_license=license_id, attribution_required=True)
            self.check(h)
            proposal["attribution_required"] = False
            self.check(h, license_id == "CC0-1.0")
        for bad in ("GPL-3.0-only", "AGPL-3.0-only", "LGPL-2.1-only", "MPL-2.0", "NOASSERTION",
                    "Unlicense", "MIT OR GPL-3.0-only", "mit", "", None):
            proposal.update(spdx_license=bad, attribution_required=True)
            self.check(h, False)

    def test_harvest_source_time_and_count(self):
        h = self.harvest
        p = h["proposals"][0]
        rows = [dict(p, source_url=f"https://example.com/lib{i}") for i in range(4)]
        for size in range(5):
            self.check(dict(h, proposals=rows[:size]), 1 <= size <= 3)
        self.check(dict(h, proposals=[p, p]), False)
        self.check(dict(h, proposals=[p, dict(rows[1], spdx_license="GPL-3.0-only")]), False)
        self.check(dict(h, generated_at="2026-02-30T00:00:00Z"), False)
        for url in ("http://example.com/a", "https:///", "https://user@example.com/a",
                    "https://example.com/a?key=secret", "https://example.com/%zz", "https://example.com/a\n"):
            self.check(dict(h, proposals=[dict(p, source_url=url)]), False)


if __name__ == "__main__":
    unittest.main()
