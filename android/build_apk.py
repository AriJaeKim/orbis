#!/usr/bin/env python3
"""Build the Fleet Watch app (android/README.md) into android/build/cuw-companion-<version>.apk. Standard library only.

  python3 android/build_apk.py [--unsigned] [--sdk DIR] [--java-home DIR] [--build-tools 35.0.0]
                               [--platform android-35]

It runs the Android SDK tools directly, with no Gradle: aapt2 compile and link (against the platform's android.jar),
javac --release 11 (the app's sources, the generated R.java and the self-test's LinkFixtures.java, which
tests/generate_link_fixtures.py makes from tests/fixtures/remote_links.json), d8 --min-api 26, zipalign, then
apksigner sign with the standard Android debug key and apksigner verify. Only a verified result replaces the signed
output. The debug key is ~/.android/debug.keystore (alias androiddebugkey, password android, as every Android SDK
uses); when it is missing, the JDK's keytool makes it.

--unsigned stops after zipalign and writes android/build/cuw-companion-<version>-unsigned.apk instead. It never
looks for keytool or apksigner and never looks at or makes a keystore, so the owner signs it with their own key
(android/README.md). Android installs no unsigned APK. A signed APK from an earlier build is left as it is.

Inputs: --sdk, else ANDROID_SDK_ROOT, else ANDROID_HOME; --java-home, else JAVA_HOME, else the JDK that javac on
PATH belongs to. It works on Linux and macOS, and on Windows it uses the tools' .exe and .bat names. It never
downloads anything: a missing tool is an error that names it. Intermediate files go to android/build/obj/, which
each run replaces. Prints the APK's path, size and SHA256. Exit status: 0 built; 1 failed.
"""
import argparse
import hashlib
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
PACKAGE = 'cuw.companion'
VERSION_CODE = 1
VERSION_NAME = '0.1.0'
MIN_SDK = 26
TARGET_SDK = 35
BUILD_TOOLS = '35.0.0'
PLATFORM = 'android-35'
JAVA_RELEASE = '11'
APK_NAME = 'cuw-companion-%s.apk' % VERSION_NAME
UNSIGNED_NAME = 'cuw-companion-%s-unsigned.apk' % VERSION_NAME
SAMPLE_NAME = 'cuw-companion-%s-sample.apk' % VERSION_NAME
SAMPLE_UNSIGNED_NAME = 'cuw-companion-%s-sample-unsigned.apk' % VERSION_NAME
# The self-test's fixture array is generated from the source checkout's fixture (android/README.md).
GENERATOR = os.path.join(os.path.dirname(HERE), 'tests', 'generate_link_fixtures.py')
DEBUG_ALIAS = 'androiddebugkey'
DEBUG_PASS = 'android'  # the Android SDK's published debug-key password, not a secret
DEBUG_DNAME = 'CN=Android Debug,O=Android,C=US'
ZIP_DATE_TIME = (1981, 1, 1, 0, 0, 0)
IS_WIN = os.name == 'nt'
SDK_HINT = 'install it with the Android SDK; this script downloads nothing'
JDK_HINT = 'JAVA_HOME or --java-home must be a JDK 11 or newer, not a Java runtime; this script downloads nothing'


class Stop(Exception):
    pass


def say(text):
    """One progress line, flushed, so a captured log shows each step before the error that stops it."""
    print(text, flush=True)


def find_tool(folder, name, kinds, hint=SDK_HINT):
    """The tool's file in folder: on Windows the first of name + each of kinds that exists, elsewhere name."""
    names = [name + k for k in kinds] if IS_WIN else [name]
    for n in names:
        path = os.path.join(folder, n)
        if os.path.isfile(path):
            return path
    raise Stop('%s was not found in %s (%s)' % (' or '.join(names), folder, hint))


def java_home(arg):
    home = arg or os.environ.get('JAVA_HOME')
    if not home:
        javac = shutil.which('javac')
        if javac:
            home = os.path.dirname(os.path.dirname(os.path.realpath(javac)))
    if not home:
        raise Stop('no JDK: pass --java-home or set JAVA_HOME (a Java runtime without javac is not enough)')
    return os.path.abspath(home)


def sdk_root(arg):
    root = arg or os.environ.get('ANDROID_SDK_ROOT') or os.environ.get('ANDROID_HOME')
    if not root:
        raise Stop('no Android SDK: pass --sdk or set ANDROID_SDK_ROOT')
    return os.path.abspath(root)


def run(cmd, env, show=False):
    """Run one tool; a failure stops the build with its output. Returns its stdout."""
    try:
        p = subprocess.run(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, universal_newlines=True,
                           timeout=600)
    except (OSError, subprocess.TimeoutExpired) as e:
        raise Stop('%s did not run: %s' % (os.path.basename(cmd[0]), e))
    if p.returncode != 0:
        raise Stop('%s failed (exit %s):\n%s' % (os.path.basename(cmd[0]), p.returncode, p.stdout.strip()))
    if show and p.stdout.strip():
        say(p.stdout.strip())
    return p.stdout


def files_under(folder, ext):
    out = []
    for dp, dns, fns in os.walk(folder):
        dns.sort()
        out += [os.path.join(dp, f) for f in sorted(fns) if f.endswith(ext)]
    return out


def debug_keystore(keytool, env):
    """~/.android/debug.keystore, made with keytool (the standard debug key) when it is missing.

    Its password is public, so on Linux and macOS a new keystore is readable by its owner only (folder 0700, file
    0600): whoever can read it can sign an update that installs over the app. An existing keystore is left as it is.
    """
    folder = os.path.join(os.path.expanduser('~'), '.android')
    path = os.path.join(folder, 'debug.keystore')
    if not os.path.isfile(path):
        say('making the standard Android debug key: %s' % path)
        old = None if IS_WIN else os.umask(0o077)
        try:
            if not os.path.isdir(folder):
                os.makedirs(folder)
                if not IS_WIN:
                    os.chmod(folder, 0o700)
            key_env = dict(env, CUW_DEBUG_KS_PASS=DEBUG_PASS, CUW_DEBUG_KEY_PASS=DEBUG_PASS)
            run([keytool, '-genkeypair', '-keystore', path, '-storepass:env', 'CUW_DEBUG_KS_PASS', '-alias',
                 DEBUG_ALIAS, '-keypass:env', 'CUW_DEBUG_KEY_PASS', '-keyalg', 'RSA', '-keysize', '2048', '-validity',
                 '10000', '-dname', DEBUG_DNAME], key_env)
            if not IS_WIN:
                os.chmod(path, 0o600)
        finally:
            if old is not None:
                os.umask(old)
    return path


def add_dex(apk, dex):
    """Put classes.dex into the APK that aapt2 linked, leaving its own entries (resources.arsc stays stored)."""
    with zipfile.ZipFile(apk, 'a', zipfile.ZIP_DEFLATED) as z:
        info = zipfile.ZipInfo('classes.dex', date_time=ZIP_DATE_TIME)
        info.compress_type = zipfile.ZIP_DEFLATED
        with open(dex, 'rb') as f:
            z.writestr(info, f.read())


def pack_classes(classes_dir, jar_path):
    """Bundle compiled .class files into a stored zip so d8 takes one path and cannot overflow Windows cmd limits."""
    with zipfile.ZipFile(jar_path, 'w', zipfile.ZIP_STORED) as z:
        for path in files_under(classes_dir, '.class'):
            arcname = os.path.relpath(path, classes_dir).replace(os.sep, '/')
            info = zipfile.ZipInfo(arcname, date_time=ZIP_DATE_TIME)
            info.compress_type = zipfile.ZIP_STORED
            with open(path, 'rb') as f:
                z.writestr(info, f.read())
    return jar_path


def generate_fixtures(gen):
    """Writes the self-test's LinkFixtures.java into gen with tests/generate_link_fixtures.py; returns its path."""
    if not os.path.isfile(GENERATOR):
        raise Stop('%s was not found: build from a Fleet Watch source checkout, which has tests/' % GENERATOR)
    spec = importlib.util.spec_from_file_location('fw_generate_link_fixtures', GENERATOR)
    module = importlib.util.module_from_spec(spec)
    try:
        spec.loader.exec_module(module)
        return str(module.generate(os.path.join(gen, 'cuw', 'companion', 'LinkFixtures.java')))
    except (OSError, ValueError) as e:
        raise Stop('the self-test fixtures could not be generated: %s' % e)


def generate_dashboard_build(gen, sample=False):
    """Sample cards are compiled in but never shown by a normal build."""
    package = os.path.join(gen, 'cuw', 'companion')
    os.makedirs(package, exist_ok=True)
    with open(os.path.join(package, 'DashboardBuild.java'), 'w', encoding='utf-8', newline='\n') as f:
        f.write('package cuw.companion;\nfinal class DashboardBuild {\n')
        f.write('    static final boolean SAMPLE = %s;\n' % ('true' if sample else 'false'))
        f.write('    private DashboardBuild() { }\n}\n')


def output_name(sample, signing):
    return (SAMPLE_NAME if signing else SAMPLE_UNSIGNED_NAME) if sample else (APK_NAME if signing else UNSIGNED_NAME)


def build(a):
    signing = not a.unsigned
    out_dir = os.path.join(HERE, 'build')
    sample = getattr(a, 'sample', False)
    if sample:
        say('SAMPLE BUILD: synthetic numbers, do not distribute')
    apk = os.path.join(out_dir, output_name(sample, signing))
    if not signing and os.path.exists(apk):
        # First, before any toolchain lookup, so every failed --unsigned run (a missing JDK, SDK, platform or
        # tool included) leaves no stale unsigned APK behind. Only this version's unsigned APK: a signed APK and
        # every other file are left as they are.
        os.remove(apk)
    jdk = java_home(a.java_home)
    sdk = sdk_root(a.sdk)
    bt = os.path.join(sdk, 'build-tools', a.build_tools)
    android_jar = os.path.join(sdk, 'platforms', a.platform, 'android.jar')
    if not os.path.isfile(android_jar):
        raise Stop('%s was not found (install the %s platform)' % (android_jar, a.platform))
    jbin = os.path.join(jdk, 'bin')
    javac = find_tool(jbin, 'javac', ('.exe',), JDK_HINT)
    aapt2 = find_tool(bt, 'aapt2', ('.exe',))
    d8 = find_tool(bt, 'd8', ('.bat',))
    zipalign = find_tool(bt, 'zipalign', ('.exe',))
    if signing:  # --unsigned never looks for the signing tools
        keytool = find_tool(jbin, 'keytool', ('.exe',), JDK_HINT)
        apksigner = find_tool(bt, 'apksigner', ('.bat',))
    env = dict(os.environ, JAVA_HOME=jdk, PATH=jbin + os.pathsep + os.environ.get('PATH', ''))
    steps = 6 if signing else 4

    obj = os.path.join(out_dir, 'obj')
    if os.path.isdir(obj):
        shutil.rmtree(obj)
    gen, classes, dex = (os.path.join(obj, d) for d in ('gen', 'classes', 'dex'))
    for d in (gen, classes, dex):
        os.makedirs(d)
    res_zip = os.path.join(obj, 'res.zip')
    classes_jar = os.path.join(obj, 'classes.jar')
    unsigned = os.path.join(obj, 'unsigned.apk')
    aligned = os.path.join(obj, 'aligned.apk')

    say('1/%d aapt2 compile + link' % steps)
    run([aapt2, 'compile', '--dir', os.path.join(HERE, 'res'), '-o', res_zip], env)
    run([aapt2, 'link', '-o', unsigned, '-I', android_jar, '--manifest', os.path.join(HERE, 'AndroidManifest.xml'),
         '--java', gen, '--min-sdk-version', str(MIN_SDK), '--target-sdk-version', str(TARGET_SDK),
         '--version-code', str(VERSION_CODE), '--version-name', VERSION_NAME, res_zip], env)

    say('2/%d javac --release %s' % (steps, JAVA_RELEASE))
    generate_fixtures(gen)
    generate_dashboard_build(gen, getattr(a, 'sample', False))
    sources = files_under(os.path.join(HERE, 'src'), '.java') + files_under(gen, '.java')
    run([javac, '--release', JAVA_RELEASE, '-encoding', 'UTF-8', '-Xlint:all,-options', '-Werror', '-classpath',
         android_jar, '-d', classes] + sources, env, show=True)

    say('3/%d d8 --min-api %d' % (steps, MIN_SDK))
    pack_classes(classes, classes_jar)
    run([d8, '--release', '--min-api', str(MIN_SDK), '--lib', android_jar,
         '--output', dex, classes_jar], env, show=True)
    add_dex(unsigned, os.path.join(dex, 'classes.dex'))

    say('4/%d zipalign' % steps)
    run([zipalign, '-f', '-p', '4', unsigned, aligned], env)  # under obj/: a failed run leaves nothing in build/

    if signing:
        say('5/6 apksigner sign (debug key)')
        keystore = debug_keystore(keytool, env)
        sign_env = dict(env, CUW_DEBUG_KS_PASS=DEBUG_PASS, CUW_DEBUG_KEY_PASS=DEBUG_PASS)
        # Keep the candidate on the same filesystem without touching the final path until verification passes.
        with tempfile.TemporaryDirectory(prefix='signed-', dir=obj) as scratch:
            candidate = os.path.join(scratch, 'candidate.apk')
            run([apksigner, 'sign', '--ks', keystore, '--ks-key-alias', DEBUG_ALIAS, '--ks-pass',
                 'env:CUW_DEBUG_KS_PASS', '--key-pass', 'env:CUW_DEBUG_KEY_PASS', '--v4-signing-enabled', 'false',
                 '--out', candidate, aligned], sign_env)

            say('6/6 apksigner verify')
            verdict = run([apksigner, 'verify', '--verbose', candidate], env)
            os.replace(candidate, apk)
        for line in verdict.splitlines():
            if line.startswith('Verifies') or (line.startswith('Verified using') and line.endswith('true')):
                say('  ' + line)
    elif os.path.isfile(aligned):
        os.replace(aligned, apk)
    else:
        raise Stop('zipalign wrote no %s' % aligned)

    h = hashlib.sha256()
    with open(apk, 'rb') as f:
        h.update(f.read())
    say(apk)
    say('%s bytes' % format(os.path.getsize(apk), ','))
    say('SHA256 ' + h.hexdigest())
    if not signing:
        say('UNSIGNED: sign it with your own key before installing (android/README.md)')
    return apk


def main(argv=None):
    ap = argparse.ArgumentParser(description='Build the Fleet Watch phone app APK (android/README.md).')
    ap.add_argument('--unsigned', action='store_true',
                    help='stop before signing: no keytool, apksigner or keystore; writes %s' % UNSIGNED_NAME)
    ap.add_argument('--sample', action='store_true', help='show clearly labelled synthetic dashboard examples')
    ap.add_argument('--sdk', help='Android SDK folder (default: ANDROID_SDK_ROOT, then ANDROID_HOME)')
    ap.add_argument('--java-home', help='JDK folder, 11 or newer (default: JAVA_HOME, then javac on PATH)')
    ap.add_argument('--build-tools', default=BUILD_TOOLS, help='build-tools version (default %s)' % BUILD_TOOLS)
    ap.add_argument('--platform', default=PLATFORM, help='platform to compile against (default %s)' % PLATFORM)
    a = ap.parse_args(argv)
    try:
        build(a)
    except Stop as e:
        print('build_apk: %s' % e, file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
