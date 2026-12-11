"""Tests for what the phone app's button does (android/src/cuw/companion/LaunchChoice.java) and its launch self-test
(SelfTest.java), on a desktop JVM:

- the one-time question is asked only after a hand-off Windows App took, and only while there is no answer; anything
  but a saved "yes" or "no" reads as unanswered, never as Yes;
- after a No the tap opens Windows App itself, with no URI, whatever link is saved, and with none;
- otherwise the saved link is checked on every tap: none means "set the link", a link that fails is refused with the
  check's reason (Chrome Remote Desktop's with RDP_ONLY) and a good one goes out in its lower-case canonical form;
- when the check itself cannot run (LinkCheck's static patterns failing to compile: ExceptionInInitializerError on
  the first use, NoClassDefFoundError after; a stack overflow; a RuntimeException), the tap and Save fail closed:
  nothing is handed off or saved, a No still opens Windows App, and an OutOfMemoryError is never swallowed;
- the self-test passes over the generated LinkFixtures (70 rows plus the RULES check) and catches every mutant.

    python -I -B -X utf8 tests/test_android_launch_choice.py

It compiles LinkCheck, LaunchChoice, SelfTest, tests/android/LaunchChoiceCli.java and the generated LinkFixtures.java
(javac --release 11, no android.jar: all of it is pure Java). It needs a JDK 11 or newer, from JAVA_HOME or javac on
PATH; without one it skips.
"""
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(ROOT, 'android', 'src', 'cuw', 'companion')
CLI = os.path.join(ROOT, 'tests', 'android', 'LaunchChoiceCli.java')


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


LC = load('fw_android_linkcheck_jdk', os.path.join(ROOT, 'tests', 'test_android_linkcheck.py'))
RD = sys.modules['remote_desk']
JDK = LC.find_jdk()
NO_WINDOW = LC.NO_WINDOW

UNANSWERED, OPENED, NOT_OPENED = 0, 1, 2
SET_LINK, HAND_OFF, WINDOWS_APP, REFUSED, CHECK_FAILED = 0, 1, 2, 3, 4
GOOD = 'rdp://full%20address=s:pc.tail1234.ts.net'
UPPER = 'RDP://Full%20Address=s:PC.Tail1234.TS.NET'
CRD = 'https://remotedesktop.google.com/access'
BAD = ('', 'rdp://full%20address=s:pc.example.com', 'rdp://full%20address=s:8.8.8.8', 'http://pc.tail1234.ts.net',
       'rdp://full%20address=s:pc.tail1234.ts.net;alternate shell:s:cmd', 'not a link')
TYPED = (' pc.tail1234.ts.net ', '100.101.102.103:3390', 'RDP://Full%20Address=s:PC.Tail1234.TS.NET', 'pc.example.com',
         'pc tail', CRD, '', '8.8.8.8')
STORED = ('yes', 'no', None, '', 'Yes', 'NO', ' yes', 'yes\n', 'true', '1', 'opened', 'ja')


def hx(text):
    return '-' if text is None else text.encode('utf-8').hex()


def unhx(text):
    return None if text == '-' else bytes.fromhex(text).decode('utf-8')


@unittest.skipIf(JDK is None, 'no JDK 11 or newer (javac) found: set JAVA_HOME or put javac on PATH')
class JavaLaunchChoice(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        javac, cls.java = JDK
        cls.tmp = tempfile.mkdtemp(prefix='fw-android-launch-')
        cls.addClassCleanup(shutil.rmtree, cls.tmp, ignore_errors=True)
        generator = load('fw_generate_link_fixtures', os.path.join(ROOT, 'tests', 'generate_link_fixtures.py'))
        generated = str(generator.generate(os.path.join(cls.tmp, 'LinkFixtures.java')))
        sources = [os.path.join(SRC, name + '.java') for name in ('LinkCheck', 'LaunchChoice', 'SelfTest')]
        p = subprocess.run([javac, '--release', '11', '-encoding', 'UTF-8', '-Xlint:all', '-Werror', '-d', cls.tmp]
                           + sources + [CLI, generated], capture_output=True, text=True, timeout=300,
                           creationflags=NO_WINDOW)
        if p.returncode != 0:
            raise AssertionError('javac failed:\n' + p.stdout + p.stderr)

    def ask(self, lines):
        p = subprocess.run([self.java, '-Xshare:auto', '-cp', self.tmp, 'cuw.companion.LaunchChoiceCli'],
                           input=''.join(line + '\n' for line in lines), capture_output=True, text=True,
                           encoding='ascii', timeout=120, creationflags=NO_WINDOW)
        if p.returncode != 0:
            raise AssertionError('LaunchChoiceCli failed: %s' % p.stderr)
        out = p.stdout.split('\n')[:-1]
        self.assertEqual(len(out), len(lines), out)
        return out

    def taps(self, pairs):
        answers = []
        for line in self.ask(['tap %d %s' % (answer, hx(link)) for answer, link in pairs]):
            action, uri, reason = line.split(' ')
            answers.append((int(action), unhx(uri), unhx(reason)))
        return answers

    def test_only_yes_and_no_are_answers(self):
        got = dict(zip(STORED, (int(x) for x in self.ask(['parse ' + hx(s) for s in STORED]))))
        self.assertEqual(got.pop('yes'), OPENED)
        self.assertEqual(got.pop('no'), NOT_OPENED)
        self.assertEqual(set(got.values()), {UNANSWERED}, got)
        stored = self.ask(['store %d' % a for a in (UNANSWERED, OPENED, NOT_OPENED, 3, -1, 99)])
        self.assertEqual([unhx(s) for s in stored], [None, 'yes', 'no', None, None, None])

    def test_asked_once_and_only_after_a_hand_off(self):
        lines, want = [], []
        for answer in (UNANSWERED, OPENED, NOT_OPENED, 7, -1):
            for handed_off in (0, 1):
                lines.append('ask %d %d' % (answer, handed_off))
                want.append('1' if handed_off and answer not in (OPENED, NOT_OPENED) else '0')
        self.assertEqual(self.ask(lines), want)

    def test_no_opens_windows_app_with_no_uri_even_with_no_link(self):
        links = (None, GOOD, UPPER, CRD) + BAD
        for link, tap in zip(links, self.taps([(NOT_OPENED, link) for link in links])):
            with self.subTest(link=link):
                self.assertEqual(tap, (WINDOWS_APP, None, None))

    def test_yes_and_unanswered_keep_the_link_route(self):
        for answer in (UNANSWERED, OPENED, 5):
            with self.subTest(answer=answer):
                good, upper, none = self.taps([(answer, GOOD), (answer, UPPER), (answer, None)])
                self.assertEqual(good, (HAND_OFF, GOOD, None))
                self.assertEqual(upper, (HAND_OFF, 'rdp://full%20address=s:PC.Tail1234.TS.NET', None))
                self.assertTrue(upper[1].startswith(RD.RDP_PREFIX))
                self.assertEqual(none, (SET_LINK, None, None))

    def test_a_link_that_fails_is_refused_with_the_checks_reason(self):
        pairs = [(answer, link) for answer in (UNANSWERED, OPENED) for link in BAD + (CRD,)]
        for (answer, link), tap in zip(pairs, self.taps(pairs)):
            with self.subTest(answer=answer, link=link):
                self.assertEqual(tap[:2], (REFUSED, None))
                if link == CRD:
                    self.assertEqual(tap[2], LC.RDP_ONLY)
                else:
                    self.assertEqual(tap[2], RD.validate_link(link)[2])

    def test_every_fixture_follows_the_check(self):
        cases = LC.cases()
        for case, tap in zip(cases, self.taps([(OPENED, c['link']) for c in cases])):
            with self.subTest(link=case['link']):
                ok, kind, reason = RD.validate_link(case['link'])
                if ok and kind == 'rdp':
                    self.assertEqual(tap, (HAND_OFF, RD.RDP_PREFIX + case['link'][len(RD.RDP_PREFIX):], None))
                elif ok:
                    self.assertEqual(tap, (REFUSED, None, LC.RDP_ONLY))
                else:
                    self.assertEqual(tap, (REFUSED, None, reason))

    def tap_with(self, lines):
        out = []
        for line in self.ask(lines):
            if line.startswith('escaped '):
                out.append(tuple(line.split(' ')))
                continue
            action, uri, reason, seen = line.split(' ')
            out.append((int(action), unhx(uri), unhx(reason), seen))
        return out

    def save_with(self, lines):
        out = []
        for line in self.ask(lines):
            if line.startswith('escaped '):
                out.append(tuple(line.split(' ')))
                continue
            failed, link, reason, seen = line.split(' ')
            out.append((failed == '1', unhx(link), unhx(reason), seen))
        return out

    def test_the_real_check_through_the_boundary_is_unchanged(self):
        pairs = [(answer, link) for answer in (UNANSWERED, OPENED) for link in (GOOD, UPPER, CRD) + BAD]
        taps = self.tap_with(['tap-with real %d %s' % (answer, hx(link)) for answer, link in pairs])
        self.assertEqual([t[:3] for t in taps], self.taps(pairs))
        self.assertEqual({t[3] for t in taps}, {'-'})
        saves = self.save_with(['save-with real ' + hx(t) for t in TYPED])
        for typed, save in zip(TYPED, saves):
            with self.subTest(typed=typed):
                ok, _, reason = LC.input_py(typed)
                if ok:
                    self.assertEqual(save, (False, LC.canonical_py(LC.build_py(typed)), None, '-'))
                else:
                    self.assertEqual(save, (False, None, reason, '-'))
        self.assertEqual([s[1] is not None for s in saves], [True, True, True, False, False, False, False, False])

    def test_a_check_that_cannot_initialize_fails_closed_on_every_tap_and_save(self):
        """LinkCheck's patterns failing in its static initializer: the first use throws ExceptionInInitializerError,
        every later one NoClassDefFoundError. Each tap that needs the check refuses, with no URI and no reason; a No
        still opens Windows App without touching the check; Save stores nothing. One JVM, so the order is real."""
        out = self.ask(['tap-with init %d %s' % (UNANSWERED, hx(GOOD)),  # the first use: the initializer throws
                        'tap-with init %d %s' % (OPENED, hx(GOOD)),  # after it, the class is unusable for good
                        'save-with init ' + hx('pc.tail1234.ts.net'),
                        'tap-with init %d %s' % (NOT_OPENED, hx(GOOD)),  # the no-link Windows App route stays
                        'tap-with init %d -' % OPENED,  # no link: set it; the check is never called
                        'save-with init ' + hx(GOOD),
                        'tap-with init %d %s' % (OPENED, hx(UPPER))])
        fields = [line.split(' ') for line in out]
        taps = [(int(f[0]), unhx(f[1]), unhx(f[2]), f[3]) for f in fields]
        saves = [(f[0] == '1', unhx(f[1]), unhx(f[2]), f[3]) for f in fields]
        self.assertEqual(taps[0], (CHECK_FAILED, None, None, 'ExceptionInInitializerError'))
        self.assertEqual(taps[1], (CHECK_FAILED, None, None, 'NoClassDefFoundError'))
        self.assertEqual(saves[2], (True, None, None, 'NoClassDefFoundError'))
        self.assertEqual(taps[3], (WINDOWS_APP, None, None, '-'))
        self.assertEqual(taps[4], (SET_LINK, None, None, '-'))
        self.assertEqual(saves[5], (True, None, None, 'NoClassDefFoundError'))
        self.assertEqual(taps[6], (CHECK_FAILED, None, None, 'NoClassDefFoundError'))

    def test_save_first_meets_the_initializer_error_and_fails_closed(self):
        out = self.save_with(['save-with init ' + hx(GOOD), 'save-with init ' + hx('100.101.102.103')])
        self.assertEqual(out, [(True, None, None, 'ExceptionInInitializerError'),
                               (True, None, None, 'NoClassDefFoundError')])
        taps = self.tap_with(['tap-with init %d %s' % (OPENED, hx(GOOD)), 'tap-with init %d -' % NOT_OPENED])
        self.assertEqual(taps, [(CHECK_FAILED, None, None, 'ExceptionInInitializerError'),
                                (WINDOWS_APP, None, None, '-')])  # a new JVM per ask: the first use again

    def test_a_stack_overflow_or_runtime_exception_fails_closed(self):
        for check, seen in (('stack', 'StackOverflowError'), ('runtime', 'IllegalStateException')):
            with self.subTest(check=check):
                taps = self.tap_with(['tap-with %s %d %s' % (check, a, hx(GOOD)) for a in (UNANSWERED, OPENED, 5)]
                                     + ['tap-with %s %d %s' % (check, NOT_OPENED, hx(GOOD))])
                self.assertEqual(taps, [(CHECK_FAILED, None, None, seen)] * 3 + [(WINDOWS_APP, None, None, '-')])
                self.assertEqual(self.save_with(['save-with %s %s' % (check, hx(GOOD))]), [(True, None, None, seen)])

    def test_an_out_of_memory_error_is_not_swallowed(self):
        self.assertEqual(self.tap_with(['tap-with oom %d %s' % (OPENED, hx(GOOD))]), [('escaped', 'OutOfMemoryError')])
        self.assertEqual(self.save_with(['save-with oom ' + hx(GOOD)]), [('escaped', 'OutOfMemoryError')])
        # A No never calls the check, so even this one leaves Windows App's route working.
        self.assertEqual(self.tap_with(['tap-with oom %d %s' % (NOT_OPENED, hx(GOOD))]),
                         [(WINDOWS_APP, None, None, '-')])

    def self_test(self, variant):
        passed, problems, checks, total, failed, rules = self.ask(['selftest ' + variant])[0].split(' ')
        return passed == '1', int(problems), int(checks), int(total), int(failed), rules == '1'

    def test_self_test_passes_on_the_generated_fixtures(self):
        self.assertEqual(self.self_test('as-is'), (True, 0, 71, 70, 0, True))

    def test_self_test_catches_every_mutant(self):
        want = {'flip-reason': (False, 1, 71, 70, 1, True), 'flip-ok': (False, 1, 71, 70, 1, True),
                'flip-kind': (False, 1, 71, 70, 1, True), 'rules': (False, 1, 71, 70, 0, False),
                'empty': (False, 1, 1, 0, 0, True), 'short-row': (False, 1, 71, 70, 1, True),
                'null-row': (False, 1, 71, 70, 1, True), 'null-reason': (False, 1, 71, 70, 1, True),
                'null-link': (False, 1, 71, 70, 1, True),
                'error-row': (False, 2, 71, 70, 2, True),  # an Error in a row is a failed row, never a crash
                'crashed': (False, 1, 1, 0, 0, False)}  # the run itself threw: a failure note reading "1 of 1"
        for variant, expected in want.items():
            with self.subTest(variant=variant):
                self.assertEqual(self.self_test(variant), expected)

    def test_crd_rows_pass_the_self_test(self):
        """The fixtures hold validate answers, so Chrome Remote Desktop rows pass though the button refuses them."""
        crd = [c for c in LC.cases() if c['ok'] and c.get('kind') == 'crd']
        self.assertGreaterEqual(len(crd), 1)
        self.assertEqual(self.self_test('as-is')[0], True)


if __name__ == '__main__':
    unittest.main()
