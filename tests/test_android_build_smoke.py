"""A real unsigned build of the phone app, opt-in: android/build_apk.py --unsigned with the real JDK and Android SDK,
from a temporary copy of the sources (android/, the fixture generator, its fixture and remote_desk.py), so the
checkout's android/build/ is never touched and no keystore is looked at or made. It checks the APK's entries (no
signature), that classes.dex carries LinkFixtures and SelfTest, zipalign -c, aapt2 dump badging's package, versions
and SDK levels, and the printed SHA256.

    ANDROID_SDK_ROOT=... JAVA_HOME=... python3 -I -B -X utf8 tests/test_android_build_smoke.py

It runs only when ANDROID_SDK_ROOT (or ANDROID_HOME) is set, that SDK has build_apk.py's platform (android.jar) and
build-tools (aapt2, d8 and zipalign), and a JDK 11 or newer is found (JAVA_HOME, then javac on PATH); otherwise it
skips, saying which is missing. Once all of them are there, a failed build is a failure, not a skip.
"""
import hashlib
import importlib.util
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


LC = load('fw_android_linkcheck_smoke', os.path.join(ROOT, 'tests', 'test_android_linkcheck.py'))
BA = load('fw_build_apk_smoke', os.path.join(ROOT, 'android', 'build_apk.py'))
JDK = LC.find_jdk()
SDK = os.environ.get('ANDROID_SDK_ROOT') or os.environ.get('ANDROID_HOME')
COPY = ('tests/generate_link_fixtures.py', 'tests/fixtures/remote_links.json', 'tests/support/remote_desk.py')


def missing_sdk_parts(sdk):
    """What build_apk.py needs from the SDK and this one lacks ('' when it has everything)."""
    missing = []
    if not os.path.isfile(os.path.join(sdk, 'platforms', BA.PLATFORM, 'android.jar')):
        missing.append('platforms/%s/android.jar' % BA.PLATFORM)
    bt = os.path.join(sdk, 'build-tools', BA.BUILD_TOOLS)
    for name, kinds in (('aapt2', ('.exe',)), ('d8', ('.bat',)), ('zipalign', ('.exe',))):
        try:
            BA.find_tool(bt, name, kinds)
        except BA.Stop:
            missing.append('build-tools/%s/%s' % (BA.BUILD_TOOLS, name))
    return ', '.join(missing)


MISSING = missing_sdk_parts(os.path.abspath(SDK)) if SDK else ''


@unittest.skipIf(not SDK, 'no Android SDK: set ANDROID_SDK_ROOT (or ANDROID_HOME) to run the real build')
@unittest.skipIf(bool(MISSING), 'the Android SDK at %s lacks %s: install the %s platform and build-tools %s'
                 % (SDK, MISSING, BA.PLATFORM, BA.BUILD_TOOLS))
@unittest.skipIf(JDK is None, 'no JDK 11 or newer (javac) found: set JAVA_HOME or put javac on PATH')
class UnsignedBuild(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix='fw-android-smoke-')
        cls.addClassCleanup(shutil.rmtree, cls.tmp, ignore_errors=True)
        shutil.copytree(os.path.join(ROOT, 'android'), os.path.join(cls.tmp, 'android'),
                        ignore=shutil.ignore_patterns('build', '__pycache__'))
        for rel in COPY:
            dest = os.path.join(cls.tmp, *rel.split('/'))
            os.makedirs(os.path.dirname(dest), exist_ok=True)
            shutil.copyfile(os.path.join(ROOT, *rel.split('/')), dest)
        cls.jdk = os.path.dirname(os.path.dirname(JDK[0]))
        cls.bt = os.path.join(os.path.abspath(SDK), 'build-tools', BA.BUILD_TOOLS)
        p = subprocess.run([sys.executable, '-I', '-B', os.path.join(cls.tmp, 'android', 'build_apk.py'), '--unsigned',
                            '--sdk', SDK, '--java-home', cls.jdk], stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           universal_newlines=True, timeout=900, creationflags=LC.NO_WINDOW)
        cls.code, cls.out = p.returncode, p.stdout
        cls.apk = os.path.join(cls.tmp, 'android', 'build', BA.UNSIGNED_NAME)

    def tool(self, name, kinds):
        return BA.find_tool(self.bt, name, kinds)

    def test_build_succeeds_with_the_unsigned_name(self):
        self.assertEqual(self.code, 0, self.out)
        self.assertTrue(os.path.isfile(self.apk), self.out)
        self.assertFalse(os.path.exists(os.path.join(self.tmp, 'android', 'build', BA.APK_NAME)))
        self.assertIn('UNSIGNED: sign it with your own key', self.out)
        self.assertNotIn('apksigner', self.out)

    def test_entries_and_no_signature(self):
        self.assertEqual(self.code, 0, self.out)
        with zipfile.ZipFile(self.apk) as z:
            names = z.namelist()
            dex = z.read('classes.dex')
        for needed in ('AndroidManifest.xml', 'classes.dex', 'resources.arsc'):
            self.assertIn(needed, names)
        self.assertEqual([n for n in names if n.startswith('META-INF/')], [])
        for cls in ('LinkFixtures', 'SelfTest', 'LaunchChoice', 'LinkCheck', 'MainActivity', 'SetLinkActivity'):
            self.assertIn(('Lcuw/companion/%s;' % cls).encode('ascii'), dex)
        self.assertNotIn(b'LinkCheckCli', dex)
        self.assertNotIn(b'LaunchChoiceCli', dex)

    def test_zipalign_and_badging(self):
        self.assertEqual(self.code, 0, self.out)
        p = subprocess.run([self.tool('zipalign', ('.exe',)), '-c', '-p', '4', self.apk], stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, universal_newlines=True, timeout=120, creationflags=LC.NO_WINDOW)
        self.assertEqual(p.returncode, 0, p.stdout)
        p = subprocess.run([self.tool('aapt2', ('.exe',)), 'dump', 'badging', self.apk], stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, universal_newlines=True, timeout=120, creationflags=LC.NO_WINDOW)
        self.assertEqual(p.returncode, 0, p.stdout)
        self.assertRegex(p.stdout, r"package: name='%s' versionCode='%d' versionName='%s'"
                         % (re.escape(BA.PACKAGE), BA.VERSION_CODE, re.escape(BA.VERSION_NAME)))
        self.assertIn("minSdkVersion:'%d'" % BA.MIN_SDK, p.stdout)
        self.assertIn("launchable-activity: name='cuw.companion.MainActivity'", p.stdout)
        self.assertIn("targetSdkVersion:'%d'" % BA.TARGET_SDK, p.stdout)
        self.assertNotIn('uses-permission', p.stdout)

    def test_printed_sha256(self):
        self.assertEqual(self.code, 0, self.out)
        with open(self.apk, 'rb') as f:
            digest = hashlib.sha256(f.read()).hexdigest()
        self.assertIn('SHA256 ' + digest, self.out)
        self.assertIn(format(os.path.getsize(self.apk), ',') + ' bytes', self.out)


if __name__ == '__main__':
    unittest.main()
