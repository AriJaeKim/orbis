"""Reverse ratchet: every served /v1 operation is in the contract or the shrinking baseline."""

import json
from pathlib import Path
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
try:
    from tools.daemon_routes import operations
    from tools.feature_reality import DAEMON, routing_source
finally:
    sys.path.pop(0)

BASELINE = ROOT / "docs/contract_gap_baseline.json"
VERBS = {"get", "put", "post", "delete", "options", "head", "patch", "trace"}


def served():
    return {f"{method} {path}" for method, path in operations(DAEMON, routing_source())
            if path.startswith("/v1/")}


def contracted():
    """docs/openapi.v1.json is generated from CANONICAL_V1_ROUTES; its drift has its own test."""
    spec = json.loads((ROOT / "docs/openapi.v1.json").read_text(encoding="utf-8"))
    return {f"{verb.upper()} {path}" for path, item in spec["paths"].items()
            for verb in item if verb in VERBS}


class ContractGap(unittest.TestCase):
    def test_every_served_route_is_contracted_or_listed(self):
        listed = json.loads(BASELINE.read_text(encoding="utf-8"))["uncontracted"]
        gap = served() - contracted()
        self.assertEqual(sorted(gap - set(listed)), [],
                         "add these to CANONICAL_V1_ROUTES in rust/crates/fw-contract/src/lib.rs")
        self.assertEqual(sorted(set(listed) - gap), [],
                         "these are no longer gaps: remove them from docs/contract_gap_baseline.json")
        self.assertEqual(listed, sorted(set(listed)))

    def test_contract_covers_the_core_schedule_and_prompt_surfaces(self):
        listed = json.loads(BASELINE.read_text(encoding="utf-8"))["uncontracted"]
        covered = ("/v1/cores", "/v1/schedules/{id}", "/v1/schedules/blueprints",
                   "/v1/prompt/")
        self.assertEqual([row for row in listed if row.split()[1].startswith(covered)], [])


if __name__ == "__main__":
    unittest.main()
