"""E3a synthetic offline protocol/clock tests; focused javac only, no app/device."""
import base64
import copy
from dataclasses import FrozenInstanceError
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from tests.support import phone_meter_view as e1
from tests.support import phone_meter_wire as wire
from tests.support.phone_meter_e1_fixtures import NOW, records


FIXTURE = json.loads((ROOT / 'tests/fixtures/phone_meter_wire.json').read_text(encoding='utf-8'))
SESSION = FIXTURE['session']
NO_WINDOW = getattr(subprocess, 'CREATE_NO_WINDOW', 0)


def raw(value=None):
    return json.dumps(FIXTURE['envelope'] if value is None else value, separators=(',', ':')).encode('ascii')


def payload(*, sequence=1, revision=1, remaining=10):
    value = copy.deepcopy(FIXTURE['envelope'])
    value.update(request_id=SESSION + format(sequence, '016x'), source_revision=revision,
                 snapshot_remaining_s=remaining)
    return raw(value)


def summary(clock):
    return {'invalidated': clock.display.invalidated,
            'values': [row.usage_percent for row in clock.display.rows]}


def run_steps(steps, default=None):
    clock = wire.MeterClock(SESSION)
    for step in steps:
        kind, at = step[:2]
        if kind == 'begin':
            clock.begin(at)
        elif kind == 'accept':
            clock.accept(step[2] if len(step) > 2 else default or raw(), at)
        elif kind == 'check':
            clock.recheck(at, step[2])
        elif kind == 'invalidate':
            clock.invalidate(at)
        elif kind == 'restart':
            clock = wire.MeterClock(at)
        else:
            raise AssertionError(kind)
    return summary(clock)


def malformed():
    """Every malformed wire sample must fail identically in Python and Java."""
    samples = [b'', b' ' * 4097, b'{}', b'null', b'[]', raw() + b'{}', b'\xef\xbb\xbf' + raw(),
               b'\xff', b'[' * 1500 + b']' * 1500, b'{"version":1,}',
               raw().replace(b'"version":1', b'"version":1,"version":1'),
               raw().replace(b'"usage_percent":0', b'"usage_percent":0,"usage_percent":0'),
               raw().replace(b'"version":1', b'"version":1,"vers\\u0069on":1'),
               raw().replace(b'"version":1', b'"version":01'),
               raw().replace(b'"version":1', b'"version":+1'),
               raw().replace(b'"usage_percent":0', b'"usage_percent":NaN'),
               raw().replace(b'"usage_percent":0', b'"usage_percent":1e999'),
               raw().replace(b'"usage_percent":0', b'"usage_percent":0x10')]
    for key in FIXTURE['envelope']:
        item = copy.deepcopy(FIXTURE['envelope'])
        del item[key]
        samples.append(raw(item))
    for key, values in {
            'version': [True, 1.0, '1', 0, 2, None],
            'request_id': [None, 5, SESSION, 'A' * 48, 'g' * 48, '\n' * 48],
            'source_revision': [True, 0, -1, 1.0, '1', 9007199254740992, 10 ** 200],
            'snapshot_remaining_s': [True, None, -1, 60.0001, '5', [], 10 ** 200],
            'rows': [None, [], {}, FIXTURE['envelope']['rows'][:3], FIXTURE['envelope']['rows'] * 2],
            'unrequested': ['PRIVATE_MARKER']}.items():
        for value in values:
            item = copy.deepcopy(FIXTURE['envelope'])
            item[key] = value
            samples.append(raw(item))
    for key, values in {
            'provider': ['gemini', None, True, []], 'window': ['monthly', None, 300],
            'usage_percent': [True, '0', -1, 100.001, [], {}, None],
            'current_remaining_s': [True, '0', -1, 60.001, None, {}],
            'private': ['PRIVATE_MARKER']}.items():
        for value in values:
            item = copy.deepcopy(FIXTURE['envelope'])
            item['rows'][1][key] = value
            samples.append(raw(item))
    item = copy.deepcopy(FIXTURE['envelope'])
    item['rows'][0], item['rows'][1] = item['rows'][1], item['rows'][0]
    samples.append(raw(item))
    item = copy.deepcopy(FIXTURE['envelope'])
    item['rows'][3]['current_remaining_s'] = 10
    samples.append(raw(item))
    samples.append(payload(remaining=0))
    return samples


def steady_poll_cases():
    """20-second polls must retain original values and deadlines in both models."""
    initial = copy.deepcopy(FIXTURE['envelope'])
    initial['snapshot_remaining_s'] = 60
    initial['rows'][0]['current_remaining_s'] = 60
    initial['rows'][1]['current_remaining_s'] = 25
    repeated = copy.deepcopy(initial)
    repeated['request_id'] = SESSION + '0000000000000002'
    # Even different replacement values/budgets cannot renew the same revision.
    repeated['rows'][0]['usage_percent'] = 99
    repeated['rows'][1]['current_remaining_s'] = 60
    third = copy.deepcopy(repeated)
    third['request_id'] = SESSION + '0000000000000003'
    first = [('begin', 1000), ('accept', 1500, raw(initial))]
    prefix = first + [('begin', 21000), ('accept', 21500, raw(repeated))]
    cases = [
        (prefix, False, [0, 12.5, 25, None]),
        (prefix + [('check', 26000, True)], False, [0, 12.5, 25, None]),
        (prefix + [('check', 26001, True)], False, [0, None, 25, None]),
        (prefix + [('begin', 41000), ('accept', 41500, raw(third))], False, [0, None, 25, None]),
        (prefix + [('check', 60999, True)], False, [0, None, 25, None]),
        (prefix + [('begin', 60900), ('accept', 61000, raw(third))], True, [None] * 4),
        (prefix + [('begin', 62000), ('accept', 62100, raw(third))], True, [None] * 4),
        (first + [('begin', 21000), ('accept', 26001, raw(repeated))], True, [None] * 4),
        (first + [('begin', 21000), ('accept', 21500, raw(initial))], True, [None] * 4),
        (prefix + [('accept', 21500, raw(repeated))], True, [None] * 4),
    ]
    newer = copy.deepcopy(initial)
    newer['source_revision'] = 2
    cases.append(([('begin', 1000), ('accept', 1500, raw(newer)), ('begin', 21000),
                   ('accept', 21500, raw(repeated))], True, [None] * 4))
    return cases


class WireContract(unittest.TestCase):
    def test_shared_monotonic_scenarios(self):
        for case in FIXTURE['cases']:
            with self.subTest(case=case['name']):
                self.assertEqual(run_steps(case['steps']),
                                 {'invalidated': case['invalidated'], 'values': case['values']})

    def test_all_malformed_rejected(self):
        for i, sample in enumerate(malformed()):
            with self.subTest(case=i), self.assertRaises(ValueError):
                wire.decode(sample)

    def test_exact_allowlist_and_immutable_copy(self):
        envelope = wire.decode(raw())
        self.assertEqual(envelope.rows[0].usage_percent, 0)
        self.assertEqual(envelope.rows[0].current_remaining_s, 0)
        self.assertIsNone(envelope.rows[3].usage_percent)
        with self.assertRaises(FrozenInstanceError):
            envelope.rows[0].usage_percent = 50
        self.assertIsInstance(envelope.rows, tuple)

    def test_export_retains_original_lifetime_and_recheck_result(self):
        claude, status = records()
        claude['secret'] = status['error'] = 'PRIVATE_MARKER'
        snapshot = e1.prepare(claude, status, prepared_at=NOW)
        for delay in (0, 10, 59, 60, 70):
            snapshot, encoded = wire.encode(snapshot, now=NOW + delay,
                                            request_id=SESSION + '0000000000000001', source_revision=1)
            envelope = wire.decode(encoded)
            self.assertEqual(envelope.snapshot_remaining_s, max(0, 60 - delay))
            self.assertEqual(snapshot.prepared_at, NOW)
            self.assertEqual(snapshot.valid_until, NOW + 60)
            self.assertNotIn(b'PRIVATE_MARKER', encoded)
            self.assertNotIn(b'account', encoded)
            self.assertNotIn(b'observed_at', encoded)
        self.assertTrue(snapshot.invalidated)
        self.assertEqual([r.usage_percent for r in envelope.rows], [None] * 4)

    def test_export_row_deadline_gap_and_reset_boundary(self):
        claude, status = records()
        status['meters']['codex']['as_of'] = NOW - 359
        claude['rate_limits']['five_hour']['resets_at'] = NOW + 5
        snapshot = e1.prepare(claude, status, prepared_at=NOW)
        self.assertNotIn('current_until', snapshot.rows[2].to_dict())  # E1 unchanged.
        for delay, row_budget in ((0, 1), (1, 0), (1.001, None), (5, None)):
            snapshot, encoded = wire.encode(snapshot, now=NOW + delay,
                                            request_id=SESSION + '0000000000000001', source_revision=1)
            envelope = wire.decode(encoded)
            self.assertEqual(envelope.rows[2].current_remaining_s, row_budget)
            self.assertAlmostEqual(envelope.snapshot_remaining_s, max(0, 5 - delay))
        self.assertTrue(snapshot.invalidated)

    def test_export_clock_rollback_or_invalid_clock_never_renews(self):
        snapshot = e1.prepare(*records(), prepared_at=NOW)
        snapshot = e1.recheck(snapshot, now=NOW + 10)
        for clock in (NOW + 9, None, True, float('nan'), float('inf')):
            checked, encoded = wire.encode(snapshot, now=clock,
                                            request_id=SESSION + '0000000000000001', source_revision=1)
            self.assertTrue(checked.invalidated)
            self.assertEqual(wire.decode(encoded).snapshot_remaining_s, 0)

    def test_same_revision_cannot_renew_even_with_fresh_request(self):
        steps = [('begin', 1000), ('accept', 1000), ('invalidate', 1500), ('begin', 2000),
                 ('accept', 2000, payload(sequence=2))]
        self.assertTrue(run_steps(steps)['invalidated'])
        steps[-1] = ('accept', 2000, payload(sequence=2, revision=2))
        self.assertEqual(run_steps(steps), {'invalidated': False, 'values': [0, 12.5, 25, None]})

    def test_steady_state_same_revision_preserves_rows_and_original_lifetime(self):
        for i, (steps, invalidated, values) in enumerate(steady_poll_cases()):
            with self.subTest(case=i):
                self.assertEqual(run_steps(steps), {'invalidated': invalidated, 'values': values})

    def test_bad_response_consumes_pending_even_if_valid_retried(self):
        result = run_steps([('begin', 1000), ('accept', 1000, b'{}'), ('accept', 1000)])
        self.assertTrue(result['invalidated'])

    def test_expired_in_flight_or_invalidating_one_row_does_not_restore(self):
        self.assertTrue(run_steps([('begin', 1000), ('accept', 2000)], payload(remaining=1))['invalidated'])
        steps = [('begin', 1000), ('accept', 1000), ('check', 4001, True), ('check', 4002, True)]
        self.assertEqual(run_steps(steps)['values'], [None, None, 25, None])

    def test_millisecond_clock_validation(self):
        for bad in (-1, True, 1.0, None, float('nan'), 9007199254740992):
            clock = wire.MeterClock(SESSION)
            self.assertIsNone(clock.begin(bad))
            clock.begin(1000)
            self.assertTrue(clock.accept(raw(), bad).invalidated)
        clock = wire.MeterClock(SESSION)
        self.assertTrue(clock.accept(raw(), 1000).invalidated)
        with self.assertRaises(ValueError):
            wire.MeterClock('')

    def test_fractional_expiry_does_not_gain_a_millisecond(self):
        steps = [('begin', 1000), ('accept', 1100, payload(remaining=.8)), ('check', 1800, True)]
        self.assertTrue(run_steps(steps)['invalidated'])
        item = copy.deepcopy(FIXTURE['envelope'])
        item['rows'][1]['current_remaining_s'] = .8
        steps = [('begin', 1000), ('accept', 1100, raw(item)), ('check', 1800, True)]
        self.assertEqual(run_steps(steps)['values'][1], 12.5)
        self.assertIsNone(run_steps(steps + [('check', 1801, True)])['values'][1])

    def test_no_io_clocks_or_raw_source_reads(self):
        snapshot = e1.prepare(*records(), prepared_at=NOW)
        with mock.patch('builtins.open', side_effect=AssertionError('I/O')), \
             mock.patch('socket.socket', side_effect=AssertionError('network')), \
             mock.patch('subprocess.Popen', side_effect=AssertionError('process')), \
             mock.patch('time.time', side_effect=AssertionError('wall clock')), \
             mock.patch('time.monotonic', side_effect=AssertionError('monotonic clock')):
            clock = wire.MeterClock(SESSION)
            correlation = clock.begin(1000)
            _, encoded = wire.encode(snapshot, now=NOW, request_id=correlation, source_revision=1)
            self.assertFalse(clock.accept(encoded, 1500).invalidated)
            self.assertTrue(clock.invalidate(1501).invalidated)

    def test_production_is_unwired_and_has_no_side_effect_apis(self):
        for name in ('MeterClock.java', 'MeterEnvelope.java'):
            source = (ROOT / 'android/src/cuw/companion' / name).read_text(encoding='utf-8')
            code = re.sub(r'/\*.*?\*/|//[^\n]*', '', source, flags=re.S)
            for forbidden in ('android.', 'java.net', 'java.io', 'System.', 'Runtime', 'Thread', 'Timer'):
                self.assertNotIn(forbidden, code)
        self.assertNotIn('uses-permission', (ROOT / 'android/AndroidManifest.xml').read_text(encoding='utf-8'))
        self.assertNotIn('MeterClock', (ROOT / 'android/src/cuw/companion/MainActivity.java').read_text(encoding='utf-8'))


def jdk():
    suffix = '.exe' if os.name == 'nt' else ''
    home = os.environ.get('JAVA_HOME')
    compiler = str(Path(home) / 'bin' / ('javac' + suffix)) if home else shutil.which('javac')
    if not compiler or not Path(compiler).is_file():
        return None
    java = Path(compiler).parent / ('java' + suffix)
    return (compiler, str(java)) if java.is_file() else None


@unittest.skipIf(jdk() is None, 'JDK unavailable; wire parity not verified')
class JavaWireParity(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        compiler, cls.java = jdk()
        cls.temp = tempfile.TemporaryDirectory(prefix='fw-e3a-offline-')
        cls.addClassCleanup(cls.temp.cleanup)
        files = [ROOT / 'android/src/cuw/companion' / name for name in ('MeterEnvelope.java', 'MeterClock.java')]
        files.append(ROOT / 'tests/android/MeterEnvelopeCli.java')
        result = subprocess.run([compiler, '--release', '11', '-encoding', 'UTF-8', '-Xlint:all', '-Werror',
                                 '-d', cls.temp.name] + [str(p) for p in files],
                                capture_output=True, text=True, timeout=60, creationflags=NO_WINDOW)
        if result.returncode:
            raise AssertionError('javac failed:\n' + result.stdout + result.stderr)

    def invoke(self, lines):
        result = subprocess.run([self.java, '-cp', self.temp.name, 'cuw.companion.MeterEnvelopeCli'],
                                input='\n'.join(lines) + '\n', capture_output=True, text=True,
                                encoding='utf-8', timeout=30, creationflags=NO_WINDOW)
        self.assertEqual(result.returncode, 0, result.stderr)
        output = result.stdout.splitlines()
        self.assertEqual(len(output), len(lines))
        return [json.loads(line) for line in output]

    def parity(self, cases):
        lines = []
        for steps in cases:
            tokens = []
            for step in steps:
                kind, at = step[:2]
                if kind == 'accept':
                    encoded = base64.b64encode(step[2] if len(step) > 2 else raw()).decode('ascii')
                    tokens.append('A:' + str(at) + ':' + encoded)
                elif kind == 'check':
                    tokens.append('R:' + str(at) + ':' + str(step[2]).lower())
                else:
                    tokens.append({'begin': 'B', 'invalidate': 'I', 'restart': 'N'}[kind] + ':' + str(at))
            lines.append('\t'.join(tokens))
        for i, (steps, actual) in enumerate(zip(cases, self.invoke(lines))):
            with self.subTest(case=i):
                self.assertEqual(actual, run_steps(steps))

    def test_shared_scenarios(self):
        self.parity([case['steps'] for case in FIXTURE['cases']])

    def test_strict_decoder_adversarial_parity(self):
        samples = [raw()] + malformed()
        self.assertEqual(self.invoke(['DECODE\t' + base64.b64encode(p).decode('ascii') for p in samples]),
                         [True] + [False] * (len(samples) - 1))

    def test_decoder_valid_json_variations_and_boundaries(self):
        values = [copy.deepcopy(FIXTURE['envelope']) for _ in range(5)]
        values[0]['rows'][0]['usage_percent'] = 100
        values[1]['rows'][0]['usage_percent'] = 1e-5
        values[2]['source_revision'] = wire.MAX_INTEGER
        values[3]['snapshot_remaining_s'] = 60
        for row in values[4]['rows']:
            row.update(usage_percent=None, current_remaining_s=None)
        values[4]['snapshot_remaining_s'] = 0
        samples = [raw(v) for v in values] + [json.dumps(FIXTURE['envelope'], indent=2).encode('ascii'),
                                             raw().replace(b'"version"', b'"vers\\u0069on"')]
        for sample in samples:
            wire.decode(sample)
        self.assertEqual(self.invoke(['DECODE\t' + base64.b64encode(p).decode('ascii') for p in samples]),
                         [True] * len(samples))

    def test_revisions_consumption_and_new_source_recovery(self):
        prefix = [('begin', 1000), ('accept', 1000), ('invalidate', 1500), ('begin', 2000)]
        self.parity([prefix + [('accept', 2000, payload(sequence=2, revision=rev))] for rev in (1, 2)] +
                    [[('begin', 1000), ('accept', 1000, b'{}'), ('accept', 1000)],
                     [('begin', 1000), ('accept', 2000, payload(remaining=1))],
                     [('begin', -1), ('accept', 1000)],
                     [('begin', wire.MAX_INTEGER + 1), ('accept', wire.MAX_INTEGER + 1)]])

    def test_steady_state_same_revision_preserves_rows_and_original_lifetime(self):
        self.parity([steps for steps, _, _ in steady_poll_cases()])

    def test_python_exported_e1_deadlines_drive_java_without_wall_clock(self):
        claude, status = records()
        status['meters']['codex']['as_of'] = NOW - 359
        snapshot = e1.prepare(claude, status, prepared_at=NOW)
        _, encoded = wire.encode(snapshot, now=NOW, request_id=SESSION + '0000000000000001', source_revision=1)
        self.parity([[('begin', 5000000), ('accept', 5000500, encoded), ('check', at, True)]
                     for at in (5000999, 5001000, 5001001, 5059999, 5060000)])

    def test_fractional_boundaries_and_large_monotonic_origin(self):
        item = copy.deepcopy(FIXTURE['envelope'])
        item['rows'][1]['current_remaining_s'] = .8
        self.parity([[('begin', start), ('accept', start + 100, sample), ('check', start + elapsed, True)]
                     for start in (0, wire.MAX_INTEGER - 1000)
                     for sample in (payload(remaining=.8), raw(item)) for elapsed in (799, 800, 801)])


if __name__ == '__main__':
    unittest.main()
