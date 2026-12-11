"""Static sample parity only; does not compile or visually test either platform."""
import json
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]


class SampleContractTests(unittest.TestCase):
    def test_sample_values_are_marked_and_match_sources(self):
        fixture = json.loads((ROOT / 'tests/fixtures/phone_sample_rows.json').read_text(encoding='utf-8'))
        self.assertIs(fixture['sample_only'], True)
        self.assertEqual(fixture['account_scope'], 'unverified')
        ios = (ROOT / 'ios/FWDashboardSample.swift').read_text(encoding='utf-8')
        swift_rows = re.findall(r'Row\(id: "[^"]+", source: "([^"]+)", window: "([^"]+)", state: "([^"]+)",\s*used: (\d+|nil), reset: "([^"]+)"\)', ios)
        expected = [(r['source'], r['window'], r['state'], str(r['used']) if r['used'] is not None else None,
                     r['reset']) for r in fixture['rows']]
        normalize = lambda rows: [(a, b, c, None if d in ('null', 'nil') else d, e) for a, b, c, d, e in rows]
        self.assertEqual(normalize(swift_rows), expected)
        self.assertIn('Sample data only', ios)
        self.assertIn('totals are not combined', ios)


if __name__ == '__main__':
    unittest.main()
