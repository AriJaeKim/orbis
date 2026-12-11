"""Tests for the phone app's link check (android/src/cuw/companion/LinkCheck.java) against the PC's own
(remote_desk.validate_link): every case in tests/fixtures/remote_links.json and more probes give the same answer and
the same reason, word for word; the app refuses Chrome Remote Desktop's link; and the bare-name builder follows the
Python rules: only spaces, tabs and line breaks around the input are dropped, a bare name or address with a space
gets its own reason, and a saved link starts with rdp://full%20address=s: in lower case.

    python -I -B -X utf8 tests/test_android_linkcheck.py

It compiles LinkCheck.java, tests/android/LinkCheckCli.java and the generated LinkFixtures.java (javac --release 11,
no android.jar, which also proves the check is pure Java) into a temp folder and runs it with java. It needs a JDK
11 or newer, from JAVA_HOME or javac on PATH; without one it skips. A Java runtime without javac is not a JDK.
"""
import json
import importlib.util
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SCRIPTS = os.path.join(ROOT, 'tests', 'support')
LINKCHECK = os.path.join(ROOT, 'android', 'src', 'cuw', 'companion', 'LinkCheck.java')
CLI = os.path.join(ROOT, 'tests', 'android', 'LinkCheckCli.java')
FIXTURES = os.path.join(ROOT, 'tests', 'fixtures', 'remote_links.json')
sys.path.insert(0, SCRIPTS)
import remote_desk as RD  # noqa: E402

NO_WINDOW = 0x08000000 if os.name == 'nt' else 0
EXE = '.exe' if os.name == 'nt' else ''
GOOD = 'rdp://full%20address=s:pc.tail1234.ts.net'
RDP_ONLY = "this app opens Windows App links (rdp://) only; open Chrome Remote Desktop from its own app"
BARE_SPACE = "the PC's name or address contains a space or a line break; type just the name or just the address"
AROUND = ' \t\r\n'  # what the builder drops around the input, and nothing else


def javac_major(javac):
    try:
        p = subprocess.run([javac, '-version'], capture_output=True, text=True, timeout=60, creationflags=NO_WINDOW)
    except (OSError, subprocess.TimeoutExpired):
        return None
    m = re.search(r'javac (\d+)(?:\.(\d+))?', p.stdout + p.stderr)
    if p.returncode != 0 or not m:
        return None
    major = int(m.group(1))
    return int(m.group(2) or 0) if major == 1 else major  # javac 1.8.0_x is Java 8


def find_jdk():
    """(javac, java) of a JDK 11 or newer from JAVA_HOME, then javac on PATH; None when there is none."""
    found = []
    home = os.environ.get('JAVA_HOME')
    if home:
        found.append(os.path.join(home, 'bin', 'javac' + EXE))
    on_path = shutil.which('javac')
    if on_path:
        found.append(os.path.realpath(on_path))
    for javac in found:
        java = os.path.join(os.path.dirname(javac), 'java' + EXE)
        if os.path.isfile(javac) and os.path.isfile(java) and (javac_major(javac) or 0) >= 11:
            return javac, java
    return None


JDK = find_jdk()
CORPUS_SEED = 0x43555701
CORPUS_SIZE = 5000


def cases():
    with open(FIXTURES, encoding='utf-8') as f:
        return json.load(f)['cases']


def build_py(text):
    """The builder's rules, in Python: a full link as it is, else RDP_PREFIX + host, with :3389 when no port."""
    text = text.strip(AROUND)
    if not text or '://' in text:
        return text
    return RD.RDP_PREFIX + (text if ':' in text else text + ':3389')


def app_py(link):
    """checkForApp: validate_link, except that the app refuses Chrome Remote Desktop's link."""
    ok, kind, reason = RD.validate_link(link)
    return (False, None, RDP_ONLY) if ok and kind == 'crd' else (ok, kind, reason)


def input_py(text):
    """checkInput: a bare name or address with a space, tab or line break inside gets BARE_SPACE, else checkForApp."""
    stripped = text.strip(AROUND)
    if '://' not in stripped and any(c in stripped for c in AROUND):
        return False, None, BARE_SPACE
    return app_py(build_py(text))


def canonical_py(link):
    """canonical: an accepted rdp link with its prefix in lower case; any other link as it is."""
    ok, kind, _ = app_py(link)
    return RD.RDP_PREFIX + link[len(RD.RDP_PREFIX):] if ok and kind == 'rdp' else link


def probes():
    """Links beyond the fixtures, where a port could drift: encodings, lengths, ranges, Unicode, odd escapes."""
    out = []
    for word in RD.CREDENTIAL_WORDS:
        out += [GOOD + t % word for t in ('&%s=x', '%%26%s%%3Dx', '%%2526%s%%253Dx')]
        out.append(GOOD + '&%s=x' % word.upper())
    out += ['rdp://full%20address=s:' + h for h in ('monkey.tail1234.ts.net', 'pc.tail1234.ts.net',
                                                     'reconfigured.tail1234.ts.net', 'key-pc.tail1234.ts.net')]
    label = 'a' * 63
    out += ['rdp://full%%20address=s:%s.%s.ts.net' % (label, label), 'rdp://full%%20address=s:%s.tail.ts.net' % (
        'a' * 64), 'https://remotedesktop.google.com/access' + 'x' * 480, 'rdp://full%20address=s:' + 'a' * 600,
        'rdp://full%20address=s:' + 'a' * 489, 'rdp://full%20address=s:' + 'a' * 490]
    out += ['rdp://full%20address=s:' + h for h in ('100.64.0.0', '100.127.255.255', '100.63.255.255', '100.128.0.0',
                                                     '10.0.0.1', '127.0.0.1', '0.0.0.0', '255.255.255.255',
                                                     '999.1.1.1', '100.100.100.101', '100.064.0.1', '1.2.3.4.5')]
    marker = 'zq7xv'
    out += ['rdp://full%%20address=s:%s' % marker, 'rdp://full%%20address=s:%s.example.com' % marker,
            'rdp://full%%20address=s:pc.tail1234.ts.net&%s=1' % marker, '%s://x' % marker,
            'https://%s.example.com/' % marker, 'rdp://%s' % marker, 'rdp://full%%20address=s:pc.tail1234.ts.net:%s'
            % marker]
    # Unicode: a link of astral characters is 300 characters to Python (and 600 UTF-16 units to Java); escapes
    # that decode to letters lowering to ASCII (KELVIN SIGN, DOTTED CAPITAL I); bad UTF-8; stray and short escapes.
    out += ['\U0001F600' * 300, '\U0001F600' * 600, 'rdp://full%20address=s:pc.tail1234.ts.net\u00a0',
            GOOD + '%26%E2%84%AAey%3Dx', GOOD + '%26%C4%B0key', GOOD + '%26%C3%28token', GOOD + '%F0%9F%98token',
            GOOD + '%2570wd', GOOD + '%25%', GOOD + '%', GOOD + '%4', GOOD + '%zz', GOOD + '%%32%35', GOOD + '%2a',
            GOOD + '%E2%80%8Bkey', 'rdp://full%20address=s:p%C3%A9.tail1234.ts.net', 'RDP://FULL%20ADDRESS=S:PC',
            'rdp:/full%20address=s:pc.tail1234.ts.net', 'rdp://', 'https://', '://', 'x' * 513, 'x' * 512, '\x7f',
            'rdp://full%20address=s:pc.tail1234.ts.net:65535', 'rdp://full%20address=s:pc.tail1234.ts.net:99999',
            'rdp://full%20address=s:pc.tail1234.ts.net:123456', 'rdp://full%20address=s:.tail1234.ts.net',
            'rdp://full%20address=s:pc.tail1234..net', 'rdp://full%20address=s:ts.net', 'rdp://full%20address=s:.']
    out += [GOOD + c for c in (' ', '!', '~', '\x7f', '%26ke%79', '&ke%79')]
    out += [RD.RDP_PREFIX + h for h in ('100.100.100.100', '100.100.100.228', '100.100.100.99',
        '100.100.100.36', '100.100.228.100', '[pc.tail1234.ts.net]', '[100.64.0.1]:3389')]
    return out


def differential_corpus():
    """5,000 distinct reproducible links; no network or data from this machine.

    Rotate categories so valid links, exact boundaries, malformed UTF-8, escapes,
    credential words and Unicode remain represented regardless of random choices.
    Keep the seed with RULES=1 so a failure can be reproduced by index and input.
    """
    rng = random.Random(CORPUS_SEED)
    links, seen = [], set()
    escapes = ('%', '%0', '%zz', '%25', '%2525', '%C0%AF', '%ED%A0%80', '%F4%90%80%80', '%E2%82',
               '%FF', '%80', '%C3%28', '%F0%9F%98', '%E2%84%AA', '%C4%B0')
    unicode = ('\u00a0', '\u0130', '\u212a', '\u200b', '\U0001f600', '\ufffd', '\u2028')
    while len(links) < CORPUS_SIZE:
        category = len(links) % 10
        host = 'pc%d.tail%d.ts.net' % (rng.randrange(100000), rng.randrange(100000))
        prefix = rng.choice((RD.RDP_PREFIX, RD.RDP_PREFIX.upper(), 'Rdp://Full%20Address=s:'))
        if category == 0:
            link = prefix + host + rng.choice(('', ':1', ':3389', ':65535'))
        elif category == 1:
            link = prefix + '%d.%d.%d.%d' % (rng.choice((99, 100, 101, 256)),
                    rng.choice((0, 63, 64, 65, 100, 127, 128, 255, 256)), rng.randrange(257), rng.randrange(257))
        elif category == 2:
            link = prefix + host + ':' + rng.choice(('0', '00', '01', '-1', '+1', '65536', '99999',
                    '123456', '', '1\n', '%31', str(rng.randrange(1, 65536))))
        elif category == 3:
            word = rng.choice(RD.CREDENTIAL_WORDS)
            encoded = ''.join('%%%02X' % ord(c) for c in word)
            encoded = rng.choice((word, word.upper(), encoded, encoded.replace('%', '%25')))
            link = prefix + host + rng.choice(('&', '%26', '%2526', '/')) + encoded + rng.choice(('', '=x'))
        elif category == 4:
            link = prefix + host + ''.join(rng.choices(escapes, k=rng.randrange(1, 6))) + rng.choice(
                ('key', 'token', 'secret', '', '%26pwd=x'))
        elif category == 5:
            link = rng.choice((prefix + host, 'x' * rng.choice((511, 512, 513)),
                               '\U0001f600' * rng.choice((255, 256, 300, 512, 513)))) + rng.choice(unicode)
            # Keep the boundary probes unique without turning them all into overlength inputs.
            link = link + str(rng.randrange(10000)) if link in seen else link
        elif category == 6:
            length = rng.choice((0, 1, 62, 63, 64, 65))
            label = ''.join(rng.choices('abcxyz019-', k=length))
            link = prefix + label + '.' + host.split('.', 1)[1]
        elif category == 7:
            link = rng.choice(('https://remotedesktop.google.com/access', 'rdp://', 'http://', '://',
                               'RDP:/', 'https://')) + host + rng.choice(('', '/', '?x', '#x'))
        elif category == 8:
            suffix = ''.join(rng.choices('abcXYZ019%&?#:/@\\ \t\r\n!~"$\'*,;<>^`{|}', k=rng.randrange(1, 30)))
            link = prefix + host + suffix
        else:
            link = prefix + rng.choice(('100.100.100.100', '100.064.0.1', '[::1]', '', host))
            link += rng.choice(('%', '?', '#', '&', '@', '/', '\\')) + str(rng.randrange(100000))
        if link not in seen:
            seen.add(link)
            links.append(link)
    return links


# What an owner might type: bare names and addresses, good and bad.
BUILDER_INPUTS = (
    'pc.tail1234.ts.net', 'PC.Tail1234.TS.NET', '100.64.0.1', 'pc.tail1234.ts.net:3390', '100.64.0.1:1',
    '  pc.tail1234.ts.net \n', '\tpc.tail1234.ts.net\r\n', 'pc', 'pc:3389', 'pc.example.com', '192.168.1.20',
    '100.100.100.100', 'user@pc.tail1234.ts.net', 'DOMAIN\\pc.tail1234.ts.net', 'pc.tail1234.ts.net/path',
    'pc.tail1234.ts.net&username=s:x', 'fd7a:115c:a1e0::1', '[fd7a::1]:3389', 'pc.tail1234.ts.net:',
    'pc.tail1234.ts.net:0', 'pc tail1234.ts.net', 'secret.tail1234.ts.net', 'javascript:alert(1)', '', '   ',
    'p\u0441.tail1234.ts.net', 'rdp:pc.tail1234.ts.net', 'pc.tail1234.ts.net%3A3389')
# Input with other control characters around it: the builder keeps them, so the check refuses it.
CONTROLS = ['\x00' + GOOD, GOOD + '\x1b', '\x0b' + GOOD + '\x0c', 'pc.tail1234.ts.net\x00\x00',
            '\x1fpc.tail1234.ts.net', '\x08100.64.0.1']


class Jvm(object):
    """The compiled LinkCheckCli, run once per batch of commands."""

    def __init__(self, java, classes):
        self.java, self.classes = java, classes

    def ask(self, commands):
        lines = ''.join('%s %s\n' % (cmd, text.encode('utf-8').hex()) if text is not None else cmd + '\n'
                        for cmd, text in commands)
        p = subprocess.run([self.java, '-Xshare:auto', '-cp', self.classes, 'cuw.companion.LinkCheckCli'],
                           input=lines, capture_output=True, text=True, encoding='ascii', timeout=120,
                           creationflags=NO_WINDOW)
        if p.returncode != 0:
            raise AssertionError('LinkCheckCli failed: %s' % p.stderr)
        out = p.stdout.split('\n')[:-1]
        if len(out) != len(commands):
            raise AssertionError('LinkCheckCli answered %d of %d lines' % (len(out), len(commands)))
        return out

    def check(self, links, cmd='check'):
        answers = []
        for line in self.ask([(cmd, link) for link in links]):
            ok, kind, reason = line.split(' ')
            answers.append((ok == '1', None if kind == '-' else kind, bytes.fromhex(reason).decode('utf-8')))
        return answers

    def build(self, inputs, cmd='build'):
        return [bytes.fromhex(line).decode('utf-8') for line in self.ask([(cmd, t) for t in inputs])]


@unittest.skipIf(JDK is None, 'no JDK 11 or newer (javac) found: set JAVA_HOME or put javac on PATH')
class JavaLinkCheck(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        javac, java = JDK
        cls.tmp = tempfile.mkdtemp(prefix='fw-android-linkcheck-')
        cls.addClassCleanup(shutil.rmtree, cls.tmp, ignore_errors=True)
        spec = importlib.util.spec_from_file_location('generate_link_fixtures',
                    os.path.join(ROOT, 'tests', 'generate_link_fixtures.py'))
        generator = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(generator)
        generated = str(generator.generate(os.path.join(cls.tmp, 'LinkFixtures.java')))
        p = subprocess.run([javac, '--release', '11', '-encoding', 'UTF-8', '-Xlint:all', '-Werror', '-d', cls.tmp,
                            LINKCHECK, CLI, generated], capture_output=True, text=True, timeout=300,
                           creationflags=NO_WINDOW)
        if p.returncode != 0:
            raise AssertionError('javac failed:\n' + p.stdout + p.stderr)
        cls.jvm = Jvm(java, cls.tmp)

    def test_fixture_cases(self):
        all_cases = cases()
        self.assertGreaterEqual(len(all_cases), 70)
        answers = self.jvm.check([c['link'] for c in all_cases])
        for c, (ok, kind, reason) in zip(all_cases, answers):
            with self.subTest(link=c['link']):
                self.assertIs(ok, c['ok'], reason)
                self.assertEqual(kind, c.get('kind'))
                self.assertIn(c['has'], reason)
                self.assertEqual((ok, kind, reason), RD.validate_link(c['link']))

    def test_more_probes_match_python_word_for_word(self):
        links = probes()
        for link, answer in zip(links, self.jvm.check(links)):
            with self.subTest(link=link[:80]):
                self.assertEqual(answer, RD.validate_link(link))
                if len(link) > 12:
                    self.assertNotIn(link, answer[2])
                self.assertNotIn('zq7xv', answer[2])

    def test_fixed_seed_5000_exact_results(self):
        links = differential_corpus()
        self.assertEqual(len(links), CORPUS_SIZE)
        self.assertEqual(len(set(links)), CORPUS_SIZE)
        self.assertEqual(links, differential_corpus())
        for index, (link, answer) in enumerate(zip(links, self.jvm.check(links))):
            with self.subTest(seed=CORPUS_SEED, index=index, link=link):
                self.assertEqual(answer, RD.validate_link(link))

    def test_generated_fixture_array_and_rules(self):
        self.assertEqual(self.jvm.ask([('rules', None)]), [str(RD.RULES)])
        self.assertEqual(self.jvm.ask([('fixtures', None)]), ['70'])

    def test_null_is_not_text(self):
        self.assertEqual(self.jvm.check([None], cmd='null'), [RD.validate_link(None)])

    def test_the_app_opens_windows_app_links_only(self):
        links = [c['link'] for c in cases()] + probes()
        for link, answer in zip(links, self.jvm.check(links, cmd='app')):
            with self.subTest(link=link[:80]):
                ok, kind, reason = RD.validate_link(link)
                if ok and kind == 'crd':
                    self.assertEqual(answer, (False, None, RDP_ONLY))
                else:
                    self.assertEqual(answer, (ok, kind, reason))
        self.assertNotIn('remotedesktop', RDP_ONLY)

    def test_builder_follows_the_python_rules(self):
        bare = list(BUILDER_INPUTS)
        full = [c['link'] for c in cases()] + [GOOD + ':3389', ' ' + GOOD + ' \n'] + CONTROLS
        hosts = [c['link'][len(RD.RDP_PREFIX):] for c in cases() if c['link'].startswith(RD.RDP_PREFIX)]
        inputs = bare + full + hosts
        built = self.jvm.build(inputs)
        answers = self.jvm.check(built)
        for text, link, answer in zip(inputs, built, answers):
            with self.subTest(text=text):
                self.assertEqual(link, build_py(text))
                self.assertEqual(answer, RD.validate_link(link))
        expect = {'pc.tail1234.ts.net': GOOD + ':3389', '100.64.0.1': 'rdp://full%20address=s:100.64.0.1:3389',
                  'pc.tail1234.ts.net:3390': GOOD + ':3390', '  pc.tail1234.ts.net \n': GOOD + ':3389',
                  GOOD: GOOD, ' ' + GOOD + ' \n': GOOD, '': ''}
        got = dict(zip(inputs, built))
        for text, link in expect.items():
            self.assertEqual(got[text], link, text)
        for text in ('pc.tail1234.ts.net', 'PC.Tail1234.TS.NET', '100.64.0.1', '100.64.0.1:1'):
            self.assertEqual(RD.validate_link(got[text])[:2], (True, 'rdp'), text)
        for text in CONTROLS:  # only spaces, tabs and line breaks are dropped: other controls stay and are refused
            self.assertEqual(got[text], build_py(text))
            self.assertEqual(RD.validate_link(got[text])[:2], (False, None), repr(text))

    def test_save_check_follows_the_python_rules(self):
        spaced = ['mypc .tail1234.ts.net', 'mypc.tail1234.ts.net 100.101.102.103', 'pc.tail1234.ts.net\n100.64.0.1',
                  'pc.tail1234.ts.net\t:3389', ' pc tail1234.ts.net \n', 'pc.tail1234.ts.net\r3389']
        inputs = list(BUILDER_INPUTS) + CONTROLS + spaced + [c['link'] for c in cases()]
        inputs += [' ' + GOOD + ' \n', GOOD + ' x', '\n' + GOOD + '\t']
        for text, answer in zip(inputs, self.jvm.check(inputs, cmd='input')):
            with self.subTest(text=text):
                self.assertEqual(answer, input_py(text))
                if len(build_py(text)) > 12:  # the reason never quotes the link (some name a fixed address)
                    self.assertNotIn(build_py(text), answer[2])
        for text, answer in zip(spaced, self.jvm.check(spaced, cmd='input')):
            self.assertEqual(answer, (False, None, BARE_SPACE), text)
        # a full link keeps the check's own reason for a space
        self.assertEqual(self.jvm.check([GOOD + ' x'], cmd='input'), [RD.validate_link(GOOD + ' x')])

    def test_saved_links_start_in_lower_case(self):
        links = [c['link'] for c in cases()] + probes() + CONTROLS
        links += [RD.RDP_PREFIX.upper() + '100.64.0.1:3389', 'Rdp://Full%20Address=S:pc.tail1234.ts.net']
        built = self.jvm.build(links, cmd='canon')
        answers = self.jvm.check(built, cmd='app')
        for link, canon, answer in zip(links, built, answers):
            with self.subTest(link=link[:80]):
                self.assertEqual(canon, canonical_py(link))
                self.assertEqual(answer, app_py(link))  # the same answer as for the link as typed
                if answer[0]:
                    self.assertTrue(canon.startswith(RD.RDP_PREFIX), canon)
                    self.assertEqual(canon.lower(), link.lower())
                else:
                    self.assertEqual(canon, link)
        got = dict(zip(links, built))
        self.assertEqual(got['RDP://Full%20Address=s:PC.Tail1234.TS.NET'], RD.RDP_PREFIX + 'PC.Tail1234.TS.NET')
        self.assertEqual(got[RD.RDP_PREFIX.upper() + '100.64.0.1:3389'], RD.RDP_PREFIX + '100.64.0.1:3389')


if __name__ == '__main__':
    unittest.main()
