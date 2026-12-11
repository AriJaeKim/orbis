"""Tests for android/build_apk.py with every tool mocked, so they run with no JDK and no Android SDK:

- --unsigned never looks for keytool or apksigner and never touches a keystore, writes cuw-companion-<v>-unsigned.apk,
  leaves an earlier signed APK as it is, removes a stale unsigned APK first, before any JDK or SDK lookup (so a failed
  run, a missing JDK, SDK, platform or tool included, leaves none, and the signed APK and other files survive) and
  still needs javac, aapt2, d8 and zipalign;
- keytool and apksigner are found, the debug keystore is used, and only a verified candidate replaces
  cuw-companion-<v>.apk;
- both paths generate LinkFixtures.java into android/build/obj/gen before javac and pass it to javac;
- tests/generate_link_fixtures.py is deterministic and makes the 70-row array for this RULES;

    python -I -B -X utf8 tests/test_android_build.py
"""
import contextlib
import hashlib
import importlib.util
import io
import os
import shutil
import sys
import tempfile
import unittest
import zipfile
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
APP = os.path.join(ROOT, 'android')


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BA = load('fw_build_apk_mocked', os.path.join(APP, 'build_apk.py'))
GENERATOR = load('fw_generate_link_fixtures_b', os.path.join(ROOT, 'tests', 'generate_link_fixtures.py'))
SIGNING = ('keytool', 'apksigner')


class FakeTools(object):
    """Stands in for find_tool and run: records each lookup and command and makes the files each tool would make."""

    def __init__(self, fail=None, partial=False):
        self.found, self.commands, self.fail, self.partial = [], [], fail, partial

    def find_tool(self, folder, name, kinds, hint=None):
        self.found.append(name)
        return os.path.join(folder, name)

    def run(self, cmd, env, show=False):
        tool = os.path.basename(cmd[0])
        self.commands.append([tool] + list(cmd[1:]))
        if tool == self.fail:
            if self.partial:  # the tool wrote part of its output before it failed
                with open(cmd[-1], 'wb') as f:
                    f.write(b'PK\3\4partial')
            raise BA.Stop('%s failed (exit 1):\nmocked' % tool)
        if tool == 'aapt2' and cmd[1] == 'link':
            out = cmd[cmd.index('-o') + 1]
            with zipfile.ZipFile(out, 'w') as z:
                z.writestr('AndroidManifest.xml', b'manifest')
                z.writestr('resources.arsc', b'arsc')
            r = os.path.join(cmd[cmd.index('--java') + 1], 'cuw', 'companion', 'R.java')
            os.makedirs(os.path.dirname(r), exist_ok=True)
            with open(r, 'w', encoding='utf-8') as f:
                f.write('package cuw.companion;\n')
        elif tool == 'd8':
            with open(os.path.join(cmd[cmd.index('--output') + 1], 'classes.dex'), 'wb') as f:
                f.write(b'dex\n035\0')
        elif tool == 'zipalign':
            shutil.copyfile(cmd[-2], cmd[-1])
        elif tool == 'apksigner' and cmd[1] == 'sign':
            shutil.copyfile(cmd[-1], cmd[cmd.index('--out') + 1])
        elif tool == 'apksigner' and cmd[1] == 'verify':
            return 'Verifies\nVerified using v2 scheme (APK Signature Scheme v2): true\n'
        return ''

    def tools(self):
        return [c[0] for c in self.commands]

    def command(self, tool):
        return [c for c in self.commands if c[0] == tool]


class BuildApk(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix='fw-android-build-')
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.here = os.path.join(self.tmp, 'android')
        for part in ('src', 'res'):
            shutil.copytree(os.path.join(APP, part), os.path.join(self.here, part))
        shutil.copyfile(os.path.join(APP, 'AndroidManifest.xml'), os.path.join(self.here, 'AndroidManifest.xml'))
        self.sdk = os.path.join(self.tmp, 'sdk')
        self.jdk = os.path.join(self.tmp, 'jdk')
        jar = os.path.join(self.sdk, 'platforms', BA.PLATFORM, 'android.jar')
        os.makedirs(os.path.dirname(jar))
        with open(jar, 'wb') as f:
            f.write(b'jar')
        self.home = os.path.join(self.tmp, 'home')
        os.makedirs(self.home)
        self.out = os.path.join(self.here, 'build')
        os.makedirs(self.out)

    def build(self, unsigned, tools, keystore=None, argv=None, env=None, which=None):
        if argv is None:
            argv = ['--sdk', self.sdk, '--java-home', self.jdk]
        argv = argv + (['--unsigned'] if unsigned else [])
        keystores = []

        def debug_keystore(keytool, env):
            keystores.append(keytool)
            if keystore is None:
                raise AssertionError('the keystore was looked up')
            return keystore

        stdout, stderr = io.StringIO(), io.StringIO()
        with mock.patch.object(BA, 'HERE', self.here), mock.patch.object(BA, 'find_tool', tools.find_tool), \
                mock.patch.object(BA, 'run', tools.run), mock.patch.object(BA, 'debug_keystore', debug_keystore), \
                mock.patch.dict(os.environ, {'HOME': self.home, 'USERPROFILE': self.home}), \
                mock.patch.object(BA.shutil, 'which', which or shutil.which), \
                contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            for name, value in (env or {}).items():
                if value is None:
                    os.environ.pop(name, None)
                else:
                    os.environ[name] = value
            code = BA.main(argv)
        return code, stdout.getvalue(), stderr.getvalue(), keystores

    def write(self, name, data):
        path = os.path.join(self.out, name)
        with open(path, 'wb') as f:
            f.write(data)
        return path

    def assert_fixtures_reach_javac(self, tools):
        fixtures = os.path.join(self.out, 'obj', 'gen', 'cuw', 'companion', 'LinkFixtures.java')
        self.assertTrue(os.path.isfile(fixtures))
        javac = tools.command('javac')
        self.assertEqual(len(javac), 1)
        self.assertIn(fixtures, javac[0])
        self.assertLess(tools.tools().index('aapt2'), tools.tools().index('javac'))
        with open(fixtures, encoding='utf-8') as f:
            self.assertEqual(f.read(), GENERATOR.render())

    def test_unsigned_needs_no_signing_tool_or_keystore(self):
        signed = self.write(BA.APK_NAME, b'an earlier signed APK')
        tools = FakeTools()
        code, out, err, keystores = self.build(True, tools)
        self.assertEqual(code, 0, err)
        self.assertEqual(keystores, [])
        self.assertEqual([n for n in tools.found if n in SIGNING], [])
        self.assertEqual(sorted(tools.found), ['aapt2', 'd8', 'javac', 'zipalign'])
        self.assertEqual(tools.tools(), ['aapt2', 'aapt2', 'javac', 'd8', 'zipalign'])
        apk = os.path.join(self.out, BA.UNSIGNED_NAME)
        self.assertEqual(BA.UNSIGNED_NAME, 'cuw-companion-%s-unsigned.apk' % BA.VERSION_NAME)
        self.assertNotEqual(BA.UNSIGNED_NAME, BA.APK_NAME)
        self.assertEqual(tools.command('zipalign')[0][-1], os.path.join(self.out, 'obj', 'aligned.apk'))
        self.assertFalse(os.path.exists(tools.command('zipalign')[0][-1]))  # moved into place
        with zipfile.ZipFile(apk) as z:
            names = z.namelist()
        self.assertEqual(sorted(names), ['AndroidManifest.xml', 'classes.dex', 'resources.arsc'])
        with open(signed, 'rb') as f:
            self.assertEqual(f.read(), b'an earlier signed APK')
        self.assertFalse(os.path.exists(os.path.join(self.home, '.android')))
        self.assertIn('1/4 aapt2', out)
        self.assertIn('4/4 zipalign', out)
        self.assertNotIn('apksigner', out)
        self.assertIn(apk, out)
        with open(apk, 'rb') as f:
            self.assertIn('SHA256 ' + hashlib.sha256(f.read()).hexdigest(), out)
        self.assertIn('UNSIGNED: sign it with your own key', out)
        self.assert_fixtures_reach_javac(tools)

    def test_unsigned_removes_a_stale_unsigned_apk_first(self):
        stale = self.write(BA.UNSIGNED_NAME, b'stale')
        signed = self.write(BA.APK_NAME, b'signed')
        code, out, err, keystores = self.build(True, FakeTools(fail='zipalign'))
        self.assertEqual(code, 1)
        self.assertIn('zipalign failed', err)
        self.assertFalse(os.path.exists(stale))
        self.assertTrue(os.path.exists(signed))
        self.assertEqual(keystores, [])

    def test_a_zipalign_that_writes_then_fails_leaves_no_unsigned_apk(self):
        stale = self.write(BA.UNSIGNED_NAME, b'stale')
        signed = self.write(BA.APK_NAME, b'signed')
        tools = FakeTools(fail='zipalign', partial=True)
        code, out, err, keystores = self.build(True, tools)
        self.assertEqual(code, 1)
        self.assertIn('zipalign failed', err)
        self.assertTrue(os.path.exists(tools.command('zipalign')[0][-1]))  # the partial file stays under obj/
        self.assertFalse(os.path.exists(stale))
        self.assertEqual(sorted(os.listdir(self.out)), sorted(['obj', BA.APK_NAME]))
        with open(signed, 'rb') as f:
            self.assertEqual(f.read(), b'signed')
        self.assertNotIn(BA.UNSIGNED_NAME, out)

    def test_a_preflight_failure_leaves_no_stale_unsigned_apk(self):
        no_jdk = {'JAVA_HOME': None}
        no_sdk = {'ANDROID_SDK_ROOT': None, 'ANDROID_HOME': None}
        cases = (
            ('no JDK', ['--sdk', self.sdk], no_jdk, 'no JDK'),
            ('no SDK', ['--java-home', self.jdk], no_sdk, 'no Android SDK'),
            ('no platform', ['--sdk', self.sdk, '--java-home', self.jdk, '--platform', 'android-0'], {},
             'install the android-0 platform'),
        )
        for label, argv, env, message in cases:
            with self.subTest(label):
                stale = self.write(BA.UNSIGNED_NAME, b'stale unsigned from an earlier run')
                signed = self.write(BA.APK_NAME, b'an earlier signed APK')
                other = self.write('notes.txt', b'unrelated')
                older = self.write('cuw-companion-0.0.9-unsigned.apk', b'another version')
                tools = FakeTools()
                code, out, err, keystores = self.build(True, tools, argv=argv, env=env, which=lambda name: None)
                self.assertEqual(code, 1)
                self.assertIn(message, err)
                self.assertEqual(tools.found, [])
                self.assertEqual(tools.commands, [])
                self.assertEqual(keystores, [])
                self.assertFalse(os.path.exists(stale))
                for path, data in ((signed, b'an earlier signed APK'), (other, b'unrelated'),
                                   (older, b'another version')):
                    with open(path, 'rb') as f:
                        self.assertEqual(f.read(), data)

    def test_a_signed_build_failure_leaves_both_apks(self):
        unsigned = self.write(BA.UNSIGNED_NAME, b'unsigned')
        signed = self.write(BA.APK_NAME, b'signed')
        code, out, err, keystores = self.build(False, FakeTools(), argv=['--sdk', self.sdk], env={'JAVA_HOME': None},
                                               which=lambda name: None)
        self.assertEqual(code, 1)
        self.assertIn('no JDK', err)
        self.assertTrue(os.path.exists(unsigned))
        self.assertTrue(os.path.exists(signed))

    def test_unsigned_still_needs_the_build_tools(self):
        for missing in ('javac', 'aapt2', 'd8', 'zipalign'):
            with self.subTest(missing=missing):
                tools = FakeTools()

                def find_tool(folder, name, kinds, hint=None, real=tools.find_tool, missing=missing):
                    if name == missing:
                        raise BA.Stop('%s was not found in %s' % (name, folder))
                    return real(folder, name, kinds, hint)

                tools.find_tool = find_tool
                stale = self.write(BA.UNSIGNED_NAME, b'stale')
                code, out, err, keystores = self.build(True, tools)
                self.assertFalse(os.path.exists(stale))
                self.assertEqual(code, 1)
                self.assertIn('%s was not found' % missing, err)
                self.assertEqual(tools.commands, [])
                self.assertFalse(os.path.exists(os.path.join(self.out, BA.UNSIGNED_NAME)))

    def test_signed_build_verifies_and_reports_the_final_apk(self):
        prior = b'last verified APK'
        apk = self.write(BA.APK_NAME, prior)
        verified = []

        class ObserveVerification(FakeTools):
            def run(self, cmd, env, show=False):
                if os.path.basename(cmd[0]) == 'apksigner' and cmd[1] == 'verify':
                    with open(apk, 'rb') as published, open(cmd[-1], 'rb') as candidate:
                        verified.append((published.read(), candidate.read()))
                return super().run(cmd, env, show)

        keystore = os.path.join(self.home, 'fake.keystore')  # never created or read: debug_keystore is mocked
        tools = ObserveVerification()
        code, out, err, keystores = self.build(False, tools, keystore=keystore)
        self.assertEqual(code, 0, err)
        self.assertEqual(len(keystores), 1)
        self.assertEqual(sorted(tools.found), ['aapt2', 'apksigner', 'd8', 'javac', 'keytool', 'zipalign'])
        self.assertEqual(tools.tools(), ['aapt2', 'aapt2', 'javac', 'd8', 'zipalign', 'apksigner', 'apksigner'])
        aligned = os.path.join(self.out, 'obj', 'aligned.apk')
        self.assertEqual(tools.command('zipalign')[0][-1], aligned)
        sign, verify = tools.command('apksigner')
        self.assertEqual(sign[1], 'sign')
        self.assertEqual(sign[sign.index('--ks') + 1], keystore)
        candidate = sign[sign.index('--out') + 1]
        self.assertNotEqual(candidate, apk)
        self.assertEqual(sign[-1], aligned)
        self.assertEqual(verify[1:], ['verify', '--verbose', candidate])
        self.assertTrue(os.path.isfile(apk))
        self.assertEqual(len(verified), 1)
        before, checked = verified[0]
        self.assertEqual(before, prior)
        with open(apk, 'rb') as published:
            self.assertEqual(published.read(), checked)
        self.assertIn('SHA256 ' + hashlib.sha256(checked).hexdigest(), out)
        self.assertFalse(os.path.exists(candidate))
        self.assertFalse(os.path.exists(os.path.join(self.out, BA.UNSIGNED_NAME)))
        self.assertIn('6/6 apksigner verify', out)
        self.assertIn(apk, out)
        self.assertNotIn('UNSIGNED', out)
        self.assert_fixtures_reach_javac(tools)

    def test_verify_failure_does_not_publish_a_candidate(self):
        class RejectCandidate(FakeTools):
            def run(self, cmd, env, show=False):
                result = super().run(cmd, env, show)
                if os.path.basename(cmd[0]) == 'apksigner' and cmd[1] == 'verify':
                    if not os.path.isfile(cmd[-1]):
                        raise AssertionError('verification did not receive a candidate APK')
                    raise BA.Stop('apksigner failed (exit 1): mocked verification failure')
                return result

        keystore = os.path.join(self.home, 'fake.keystore')
        apk = os.path.join(self.out, BA.APK_NAME)
        for prior in (None, b'last verified APK'):
            with self.subTest(prior=prior):
                if prior is not None:
                    self.write(BA.APK_NAME, prior)
                code, out, err, _ = self.build(False, RejectCandidate(), keystore=keystore)
                self.assertEqual(code, 1)
                self.assertIn('mocked verification failure', err)
                self.assertNotIn('SHA256', out)
                if prior is None:
                    self.assertFalse(os.path.exists(apk))
                else:
                    with open(apk, 'rb') as f:
                        self.assertEqual(f.read(), prior)

    def test_partial_sign_failure_preserves_a_previous_signed_apk(self):
        class PartialSigner(FakeTools):
            def run(self, cmd, env, show=False):
                if os.path.basename(cmd[0]) == 'apksigner' and cmd[1] == 'sign':
                    with open(cmd[cmd.index('--out') + 1], 'wb') as f:
                        f.write(b'partial signed candidate')
                    raise BA.Stop('apksigner failed (exit 1): mocked signing failure')
                return super().run(cmd, env, show)

        prior = b'last verified APK'
        apk = self.write(BA.APK_NAME, prior)
        tools = PartialSigner()
        code, out, err, _ = self.build(False, tools, keystore=os.path.join(self.home, 'fake.keystore'))
        self.assertEqual(code, 1)
        self.assertIn('mocked signing failure', err)
        self.assertNotIn('6/6 apksigner verify', out)
        self.assertNotIn('SHA256', out)
        with open(apk, 'rb') as f:
            self.assertEqual(f.read(), prior)
        self.assertEqual(sorted(os.listdir(self.out)), sorted(['obj', BA.APK_NAME]))

    def test_help_names_unsigned(self):
        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout), self.assertRaises(SystemExit):
            BA.main(['--help'])
        self.assertIn('--unsigned', stdout.getvalue())
        self.assertIn(BA.UNSIGNED_NAME, stdout.getvalue())

    def test_a_missing_generator_stops_the_build(self):
        tools = FakeTools()
        with mock.patch.object(BA, 'GENERATOR', os.path.join(self.tmp, 'nope.py')):
            code, out, err, keystores = self.build(True, tools)
        self.assertEqual(code, 1)
        self.assertIn('source checkout', err)
        self.assertNotIn('javac', tools.tools())

    def test_d8_receives_single_classes_jar_with_compiled_classes(self):
        class JavacWritesClasses(FakeTools):
            def run(self, cmd, env, show=False):
                if os.path.basename(cmd[0]) == 'javac':
                    cls_dir = cmd[cmd.index('-d') + 1]
                    pkg = os.path.join(cls_dir, 'cuw', 'companion')
                    os.makedirs(pkg, exist_ok=True)
                    for name, data in (('B.class', b'class-b'), ('A.class', b'class-a')):
                        with open(os.path.join(pkg, name), 'wb') as f:
                            f.write(data)
                return super().run(cmd, env, show=show)

        tools = JavacWritesClasses()
        code, out, err, keystores = self.build(True, tools)
        self.assertEqual(code, 0, err)
        d8_cmds = tools.command('d8')
        self.assertEqual(len(d8_cmds), 1)
        classes_jar = os.path.join(self.out, 'obj', 'classes.jar')
        dex_dir = os.path.join(self.out, 'obj', 'dex')
        out_idx = d8_cmds[0].index('--output')
        self.assertEqual(d8_cmds[0][out_idx + 1:], [dex_dir, classes_jar])
        self.assertEqual([arg for arg in d8_cmds[0] if arg.endswith('.class')], [])
        with zipfile.ZipFile(classes_jar) as z:
            self.assertEqual(z.namelist(), ['cuw/companion/A.class', 'cuw/companion/B.class'])
            self.assertEqual(z.read('cuw/companion/A.class'), b'class-a')
            self.assertEqual(z.read('cuw/companion/B.class'), b'class-b')
            for info in z.infolist():
                self.assertEqual(info.compress_type, zipfile.ZIP_STORED)
                self.assertEqual(info.date_time, BA.ZIP_DATE_TIME)


class Generator(unittest.TestCase):
    def test_deterministic_70_rows_for_this_rules(self):
        first, second = GENERATOR.render(), GENERATOR.render()
        self.assertEqual(first, second)
        self.assertEqual(hashlib.sha256(first.encode('utf-8')).hexdigest(),
                         hashlib.sha256(second.encode('utf-8')).hexdigest())
        sys.path.insert(0, os.path.join(ROOT, 'tests', 'support'))
        try:
            import remote_desk
        finally:
            sys.path.pop(0)
        self.assertIn('static final int RULES = %d;' % remote_desk.RULES, first)
        self.assertIn('package cuw.companion;', first)
        self.assertEqual(first.count('\n        {'), 70)
        tmp = tempfile.mkdtemp(prefix='fw-android-gen-')
        try:
            path = str(GENERATOR.generate(os.path.join(tmp, 'a', 'LinkFixtures.java')))
            with open(path, encoding='utf-8', newline='') as f:
                self.assertEqual(f.read(), first)
        finally:
            shutil.rmtree(tmp, ignore_errors=True)




if __name__ == '__main__':
    unittest.main()
