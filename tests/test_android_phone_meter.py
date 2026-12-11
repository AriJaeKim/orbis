"""E2 synthetic Java/E1 parity and source checks. No Android/device/live data execution."""
import base64
import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest
import xml.etree.ElementTree as ET

from tests.support import phone_meter_view as e1
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tests.support.phone_meter_e1_fixtures import NOW, records

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / 'android/src/cuw/companion'
NO_WINDOW = getattr(subprocess, 'CREATE_NO_WINDOW', 0)


def jdk():
    home = os.environ.get('JAVA_HOME')
    suffix = '.exe' if os.name == 'nt' else ''
    compiler = str(Path(home) / 'bin' / ('javac' + suffix)) if home else shutil.which('javac')
    if not compiler or not Path(compiler).is_file():
        return None
    java = Path(compiler).parent / ('java' + suffix)
    return (compiler, str(java)) if java.is_file() else None


def encoded(value):
    if value is None:
        return 'n'
    if isinstance(value, bool):
        return 't' if value else 'f'
    if isinstance(value, str):
        return 's' + base64.b64encode(value.encode('utf-8')).decode('ascii')
    if isinstance(value, dict):
        return 'm'
    if isinstance(value, list):
        return 'L' if value else 'l'
    if isinstance(value, int):
        return 'g' + str(value)
    return 'd' + {float('inf'): 'Infinity', -float('inf'): '-Infinity'}.get(value,
                                                                         'NaN' if math.isnan(value) else repr(value))


def flattened(path, value):
    result = [path + '=' + encoded(value)]
    if isinstance(value, dict):
        for key, child in value.items():
            result.extend(flattened(path + '.' + key, child))
    return result


def case(changes=(), steps=(), prepared=NOW):
    claude, status = records()
    root = {'c': claude, 's': status}
    for path, value in changes:
        parts = path.split('.')
        target = root
        for part in parts[:-1]:
            target = target[part]
        target[parts[-1]] = value
    return root, prepared, steps


def expected(item):
    root, prepared, steps = item
    try:
        snapshot = e1.prepare(root['c'], root['s'], prepared_at=prepared)
    except ValueError:
        return {'error': True}
    for now, connected in steps:
        snapshot = e1.recheck(snapshot, now=now, connected=connected)
    result = snapshot.to_dict()
    del result['version'], result['account_scope']
    for row, raw in zip(result['rows'], snapshot.rows):
        row['current_until'] = raw.current_until
    return result


@unittest.skipIf(jdk() is None, 'JDK unavailable; Java parity not verified')
class JavaPhoneMeters(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        compiler, cls.java = jdk()
        cls.temp = tempfile.TemporaryDirectory(prefix='fw-phone-e2-')
        cls.addClassCleanup(cls.temp.cleanup)
        files = [SRC / 'PhoneMeterView.java', SRC / 'DashboardSample.java',
                 ROOT / 'tests/android/PhoneMeterCli.java']
        result = subprocess.run([compiler, '--release', '11', '-encoding', 'UTF-8', '-Xlint:all', '-Werror',
                                 '-d', cls.temp.name] + [str(p) for p in files],
                                capture_output=True, text=True, timeout=60, creationflags=NO_WINDOW)
        if result.returncode:
            raise AssertionError('javac failed:\n' + result.stdout + result.stderr)

    def invoke(self, lines):
        result = subprocess.run([self.java, '-cp', self.temp.name, 'cuw.companion.PhoneMeterCli'],
                                input='\n'.join(lines) + '\n', capture_output=True, text=True,
                                encoding='utf-8', timeout=30, creationflags=NO_WINDOW)
        self.assertEqual(result.returncode, 0, result.stderr)
        output = result.stdout.splitlines()
        self.assertEqual(len(output), len(lines), output)
        return output

    def parity(self, items):
        lines = []
        for root, prepared, steps in items:
            tokens = ['P=' + encoded(prepared)] + flattened('c', root['c']) + flattened('s', root['s'])
            tokens += ['R=' + encoded(now) + ',' + str(connected).lower() for now, connected in steps]
            lines.append('\t'.join(tokens))
        results = [json.loads(line) for line in self.invoke(lines)]
        for i, (item, actual) in enumerate(zip(items, results)):
            with self.subTest(case=i):
                self.assertEqual(actual, expected(item))
        return results

    def test_four_rows_zero_fraction_and_hundred(self):
        result = self.parity([case(), case([('s.meters.codex.primary.pct', 100)])])[0]
        self.assertEqual([r['usage_percent'] for r in result['rows']], [0, 12.5, 25, 75.25])
        self.assertEqual(result['rows'][0]['value_label'], '0% used')
        self.assertTrue(result['rows'][0]['show_bar'])

    def test_invalid_percentages(self):
        values = (True, False, float('nan'), float('inf'), -1, 101, '25', 10 ** 1000)
        self.parity([case([('c.rate_limits.five_hour.used_percentage', v),
                           ('s.meters.codex.secondary.pct', v)]) for v in values])

    def test_missing_and_malformed_maps(self):
        self.parity([case([('c', None), ('s', None)]), case([('s.meters', [])]),
                     case([('c.rate_limits', 'bad')]), case([('s.meters.codex.primary', False)])])

    def test_exact_status_flags(self):
        self.parity([case([('s.meters.codex.' + key, value)]) for key, value in
                     (('ok', False), ('ok', 1), ('stale', True), ('stale', None))])

    def test_codex_duration_not_position_duplicates_missing(self):
        _, status = records()
        self.parity([case([('s.meters.codex.primary', status['meters']['codex']['secondary']),
                           ('s.meters.codex.secondary', status['meters']['codex']['primary'])]),
                     case([('s.meters.codex.primary.window_min', 300)]),
                     case([('s.meters.codex.primary.window_min', None)]),
                     case([('s.meters.codex.secondary.window_min', True)])])

    def test_provider_age_and_row_expiry_boundaries(self):
        items = []
        for provider, limit in (('claude', 1800), ('codex', 360)):
            changes = [('s.meters.' + provider + '.as_of', NOW - limit), ('c.observed_at', NOW - 1800)]
            items += [case(changes), case(changes, [(NOW + .01, True)])]
        self.parity(items)

    def test_interval_floor_default_and_overflow(self):
        items = []
        for interval, limit in ((1, 180), (None, 360), (-1, 360), (True, 360)):
            for extra in (0, .01):
                items.append(case([('s.interval_s', interval), ('s.meters.codex.as_of', NOW - limit - extra)]))
        items.append(case([('s.interval_s', 1e308)]))
        self.parity(items)

    def test_source_check_container_timestamps(self):
        items = []
        for provider in ('claude', 'codex'):
            for key in ('as_of', 'checked_at'):
                for value in (None, True, 'bad', '2026-01-01T00:00:00', float('nan'), NOW + 1):
                    items.append(case([('s.meters.' + provider + '.' + key, value)]))
        items += [case([('s.updated_at', v)]) for v in (None, 'bad', NOW + 1, NOW - 601)]
        self.parity(items)

    def test_timestamp_ordering(self):
        self.parity([case([('s.meters.codex.checked_at', NOW - 60)]),
                     case([('s.meters.claude.checked_at', NOW - 5)])])

    def test_claude_observation_written_are_not_preparation(self):
        items = [case([('c.' + key, value)]) for key in ('observed_at', 'written_at')
                 for value in (None, 'bad', NOW + 1)]
        items += [case([('c.observed_at', NOW - 1801)]), case([('c.observed_at', NOW - 30)])]
        self.parity(items)

    def test_reset_missing_malformed_passed(self):
        self.parity([case([('c.rate_limits.five_hour.resets_at', v)])
                     for v in ('bad', True, NOW, NOW - 1, None)] +
                    [case([('s.meters.codex.secondary.reset_passed', v)]) for v in (True, 'yes', [], [1])])

    def test_reset_and_sixty_second_expiry(self):
        self.parity([case([('c.rate_limits.five_hour.resets_at', NOW + seconds)], [(NOW + age, True)])
                     for seconds in (20, 60, 500) for age in (min(seconds, 60) - .01, min(seconds, 60))])

    def test_resume_recheck_never_renews(self):
        self.parity([case(steps=[(NOW + 50, True), (NOW + 61, True)])])

    def test_disconnect_rollback_and_bad_clock_are_sticky(self):
        self.parity([case(steps=[(NOW + 10, True), step, (NOW + 12, True)]) for step in
                     ((NOW + 5, True), (NOW + 11, False), (float('nan'), True), (True, True), (None, True))])

    def test_unknown_never_regains_a_number(self):
        self.parity([case([('s.meters.codex.as_of', NOW - 361)], [(NOW + 1, True), (NOW + 2, True)])])

    def test_invalid_preparation(self):
        self.parity([case(prepared=v) for v in (None, True, float('nan'), float('inf'), '1000000')])

    def test_zoned_iso_and_milliseconds(self):
        iso = '1970-01-12T13:46:40Z'
        fields = ('c.observed_at', 'c.written_at', 's.updated_at', 's.meters.claude.as_of',
                  's.meters.claude.checked_at', 's.meters.codex.as_of', 's.meters.codex.checked_at')
        self.parity([case([(key, iso) for key in fields]),
                     case([('s.meters.codex.as_of', '1970-01-12T14:46:40+01:00'),
                           ('s.meters.codex.checked_at', NOW), ('s.updated_at', NOW)]),
                     case([('s.updated_at', 1700000000000)], prepared=1700000000)])

    def test_allowlist_ignores_identifiers_and_errors(self):
        result = self.parity([case([('c.session_id', 'PRIVATE_MARKER'), ('s.error', 'PRIVATE_MARKER'),
                                    ('s.meters.codex.account_id', 'PRIVATE_MARKER')])])[0]
        self.assertNotIn('PRIVATE_MARKER', json.dumps(result))
        self.assertIsNone(result['rows'][2]['observed_at'])
        self.assertEqual(result['rows'][2]['fetched_at'], NOW - 50)

    def test_labels_tiny_percentage_and_locale_independence(self):
        self.parity([case([('s.meters.codex.secondary.pct', value)]) for value in (1e-5, .0001, 12.5, 100)])

    def test_sample_and_snapshot_immutability(self):
        self.assertEqual(self.invoke(['SELF']), ['SELF_OK'])


class AndroidPhonePresentationStatic(unittest.TestCase):
    def test_tokens_match_basic_forest_compact_contract(self):
        for folder, mode in (('values', 'light'), ('values-night', 'dark')):
            colors = {e.get('name'): e.text for e in ET.parse(ROOT / 'android/res' / folder / 'colors.xml').getroot()}
            for style in ('basic', 'forest'):
                palette = json.loads((ROOT / 'tests/fixtures/android_palette.json').read_text())[style][mode]
                for name, source in (('surface', 'surface'), ('text', 'text'), ('muted', 'muted'),
                                     ('track', 'track'), ('fill', 'meter_ok'), ('border', 'field_border')):
                    self.assertEqual(colors['phone_' + style + '_' + name].lower(), palette[source].lower())

    def test_text_and_meter_contrast(self):
        def luminance(color):
            values = [int(color[i:i + 2], 16) / 255 for i in (1, 3, 5)]
            linear = [v / 12.92 if v <= .04045 else ((v + .055) / 1.055) ** 2.4 for v in values]
            return sum(v * weight for v, weight in zip(linear, (.2126, .7152, .0722)))
        def ratio(a, b):
            light, dark = sorted((luminance(a), luminance(b)), reverse=True)
            return (light + .05) / (dark + .05)
        for style in ('basic', 'forest'):
            for mode in ('light', 'dark'):
                palette = json.loads((ROOT / 'tests/fixtures/android_palette.json').read_text())[style][mode]
                for ink in ('text', 'muted'):
                    self.assertGreaterEqual(ratio(palette[ink], palette['surface']), 4.5)
                self.assertGreaterEqual(ratio(palette['meter_ok'], palette['track']), 3)

    def test_pure_contract_has_no_io_clock_or_android_import(self):
        source = (SRC / 'PhoneMeterView.java').read_text(encoding='utf-8')
        code = re.sub(r'/\*.*?\*/|//[^\n]*', '', source, flags=re.S)
        for token in ('android.', 'java.io', 'java.net', 'System.', 'Runtime', 'ProcessBuilder',
                      'Instant.now', 'OffsetDateTime.now', 'Thread', 'Timer', 'LinkStore'):
            self.assertNotIn(token, code)

    def test_render_is_passive_wrapping_and_does_not_register_callbacks(self):
        source = (SRC / 'PhoneMeterCards.java').read_text(encoding='utf-8')
        render = source[source.index('    static void render('):source.index('    private static TextView text(')]
        for token in ('setOnClickListener', 'Thread', 'Handler', 'postDelayed', 'Timer', 'LinkStore', 'Intent'):
            self.assertNotIn(token, render)
        self.assertIn('row.usagePercent != null', render)
        self.assertIn('if (known)', render)
        self.assertIn('new LinearLayout.LayoutParams(-1, -2)', render)
        self.assertIn('view.setSingleLine(false)', source)
        self.assertIn('view.setTextSize(size)', source)
        self.assertIn('snapshot = PhoneMeterView.recheck(snapshot, snapshot.lastCheckedAt, true)', source)

    def test_sample_source_is_four_fixed_rows_without_gemini_or_stale_numbers(self):
        source = (SRC / 'DashboardSample.java').read_text(encoding='utf-8')
        self.assertIn('PhoneMeterView.prepare', source)
        self.assertNotIn('Gemini', source)
        self.assertNotIn('"Stale"', source)
        self.assertNotIn('System.', source)
        self.assertNotIn('LinkStore', source)


if __name__ == '__main__':
    unittest.main()
