"""Pure synthetic phone presentation data, not a wire or provider test."""
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent / 'support'))
from phone_dashboard_projection import project


class PhoneProjectionTests(unittest.TestCase):
    def test_separate_recent_stale_unknown_and_reset(self):
        result = project([
            {'source': 'claude', 'window': 'session', 'state': 'recent', 'used_percent': 38,
             'reset_label': 'sample reset'},
            {'source': 'codex', 'window': 'weekly', 'state': 'stale', 'used_percent': 72},
            {'source': 'claude', 'window': 'weekly', 'state': 'unknown', 'used_percent': 12}])
        self.assertEqual([r['state'] for r in result['rows']], ['recent', 'stale', 'unknown'])
        self.assertEqual(result['rows'][0]['reset_label'], 'sample reset')
        self.assertIsNone(result['rows'][1]['reset_label'])
        self.assertIsNone(result['rows'][2]['used_percent'])
        self.assertEqual(result['account_scope'], 'unverified')
        self.assertNotIn('total', result)

    def test_invalid_values_are_unknown(self):
        for value in (True, -1, 101, float('nan'), float('inf'), '38'):
            with self.subTest(value=value):
                row = project([{'source': 'claude', 'window': 'weekly', 'state': 'recent',
                                'used_percent': value}])['rows'][0]
                self.assertEqual(row['state'], 'unknown')
                self.assertIsNone(row['used_percent'])

    def test_unknown_or_unsupported_source_not_invented(self):
        self.assertEqual(project([None, {'source': 'gemini', 'window': 'weekly'}])['rows'], [])
        with self.assertRaises(ValueError):
            project(None)

    def test_ambiguous_window_is_unknown(self):
        row = {'source': 'claude', 'window': 'weekly', 'state': 'recent', 'used_percent': 38}
        self.assertTrue(all(r['state'] == 'unknown' and r['used_percent'] is None
                            for r in project([row, row])['rows']))


if __name__ == '__main__':
    unittest.main()
