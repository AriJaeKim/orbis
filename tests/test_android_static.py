"""Static checks on the phone app (android/), with no JDK or Android SDK: the manifest asks for no permissions and
exports only the launcher, the PC's link stays out of backups, logs, Recents and content capture and reaches Windows
App only, the code uses framework APIs only, the build script is standard library and offline, the release zip leaves
out build output, and the files follow the repo's rules. R3b: every screen sets FLAG_SECURE before its content, only
the two activities touch LinkStore, the self-test and the one-time question are wired without ever turning the
button off, About shows LinkCheck.RULES, and the release zip leaves out android/ entirely.

    python -I -B -X utf8 tests/test_android_static.py
"""
import ast
import importlib.util
import os
import re
import shutil
import tempfile
import unittest
import xml.etree.ElementTree as ET

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
APP = os.path.join(ROOT, 'android')
SRC = os.path.join(APP, 'src', 'cuw', 'companion')
RES = os.path.join(APP, 'res')
MANIFEST = os.path.join(APP, 'AndroidManifest.xml')
BUILD = os.path.join(APP, 'build_apk.py')
NS = '{http://schemas.android.com/apk/res/android}'
WINDOWS_APP = 'com.microsoft.rdc.androidx'
STORE_WEB = 'https://play.google.com/store/apps/details?id=' + WINDOWS_APP
CRD_URL = 'https://remotedesktop.google.com/access'  # the PC's check names it; the app refuses it
XML_NS = 'http://schemas.android.com/apk/res/android'
EXPORTABLE = ('activity', 'activity-alias', 'service', 'receiver', 'provider')
STDLIB = {'argparse', 'hashlib', 'importlib', 'os', 'shutil', 'subprocess', 'sys', 'tempfile', 'zipfile'}
ACTIVITIES = ('MainActivity.java', 'SetLinkActivity.java')  # the only classes that may touch LinkStore
PURE = ('LinkCheck.java', 'LaunchChoice.java', 'SelfTest.java')  # pure Java, run by the JVM tests
TESTS = ('test_android_static.py', 'test_android_linkcheck.py', 'test_android_launch_choice.py',
         'test_android_build.py', 'test_android_build_smoke.py')


def read(path):
    with open(path, encoding='utf-8') as f:
        return f.read()


def app_files():
    """Every file of the app's sources (android/ without android/build/ or android/fw-app/), plus the app's tests."""
    out = []
    for dp, dns, fns in os.walk(APP):
        dns[:] = sorted(d for d in dns if not (dp == APP and d in ('build', 'fw-app')) and d != '__pycache__')
        out += [os.path.join(dp, f) for f in sorted(fns)]
    out += [os.path.join(ROOT, 'tests', 'android', f) for f in sorted(os.listdir(os.path.join(ROOT, 'tests',
                                                                                              'android')))]
    out += [os.path.join(ROOT, 'tests', f) for f in TESTS]
    return out


def method_body(java, name):
    """The body of the first method called name, braces balanced (comments removed first)."""
    code = code_only(java)
    m = re.search(r'\b%s\s*\([^)]*\)\s*(?:throws [\w, ]+)?\{' % name, code)
    if not m:
        raise AssertionError('no method %s' % name)
    depth, i = 1, m.end()
    while depth:
        depth += {'{': 1, '}': -1}.get(code[i], 0)
        i += 1
    return code[m.end():i - 1]


def body_after(java, head):
    """The braces-balanced body that follows the first exact head (comments removed first), e.g. a signature."""
    code = code_only(java)
    i = code.index(head)
    i = code.index('{', i + len(head) - 1) + 1
    start, depth = i, 1
    while depth:
        depth += {'{': 1, '}': -1}.get(code[i], 0)
        i += 1
    return code[start:i - 1]


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def java_sources():
    return [os.path.join(SRC, f) for f in sorted(os.listdir(SRC)) if f.endswith('.java')]


def code_only(java):
    """Java source without comments, so a check on code is not fooled (or failed) by prose."""
    return re.sub(r'/\*.*?\*/|//[^\n]*', '', java, flags=re.S)


def a(el, name):
    return el.get(NS + name)


def assigned(path, name):
    with open(path, encoding='utf-8') as f:
        tree = ast.parse(f.read())
    for node in tree.body:
        if isinstance(node, ast.Assign) and any(isinstance(t, ast.Name) and t.id == name for t in node.targets):
            return ast.literal_eval(node.value)
    raise AssertionError('%s has no %s' % (path, name))


def java_constant(path, name):
    m = re.search(r'\b%s\s*=\s*"([^"]*)"' % name, read(path))
    if not m:
        raise AssertionError('%s has no %s' % (path, name))
    return m.group(1)


class Manifest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.root = ET.parse(MANIFEST).getroot()
        cls.app = cls.root.find('application')

    def test_package_and_label(self):
        # Compatibility identifiers: a new package or link file would orphan installed apps and their saved links.
        self.assertEqual(self.root.get('package'), 'cuw.companion')
        self.assertEqual(java_constant(os.path.join(SRC, 'LinkStore.java'), 'FILE'), 'cuw_link')
        self.assertEqual(a(self.app, 'label'), '@string/app_name')
        names = {s.get('name'): s.text for s in ET.parse(os.path.join(RES, 'values', 'strings.xml')).getroot()}
        self.assertEqual(names['app_name'], 'FW')

    def test_no_permissions_at_all(self):
        for tag in ('uses-permission', 'uses-permission-sdk-23', 'permission', 'permission-group', 'permission-tree'):
            self.assertEqual(self.root.findall('.//' + tag), [], tag)
        self.assertNotIn('android.permission', read(MANIFEST))
        for el in self.root.iter():
            self.assertIsNone(a(el, 'permission'), el.tag)

    def test_backup_is_off_and_the_link_is_excluded(self):
        self.assertEqual(a(self.app, 'allowBackup'), 'false')
        store = java_constant(os.path.join(SRC, 'LinkStore.java'), 'FILE') + '.xml'
        self.assertEqual(a(self.app, 'fullBackupContent'), '@xml/backup_rules')
        self.assertEqual(a(self.app, 'dataExtractionRules'), '@xml/data_extraction_rules')
        full = ET.parse(os.path.join(RES, 'xml', 'backup_rules.xml')).getroot()
        self.assertEqual(full.tag, 'full-backup-content')
        self.assertEqual([(e.get('domain'), e.get('path')) for e in full.findall('exclude')], [('sharedpref', store)])
        rules = ET.parse(os.path.join(RES, 'xml', 'data_extraction_rules.xml')).getroot()
        self.assertEqual(rules.tag, 'data-extraction-rules')
        for part in ('cloud-backup', 'device-transfer'):
            section = rules.find(part)
            self.assertIsNotNone(section, part)
            self.assertEqual([(e.get('domain'), e.get('path')) for e in section.findall('exclude')],
                             [('sharedpref', store)], part)
            self.assertEqual(section.findall('include'), [], part)

    def test_only_the_launcher_activity_is_exported(self):
        components = [el for tag in EXPORTABLE for el in self.app.findall(tag)]
        exported = [el for el in components if a(el, 'exported') != 'false']
        self.assertEqual(len(exported), 1, [a(el, 'name') for el in exported])
        main = exported[0]
        self.assertEqual((main.tag, a(main, 'name'), a(main, 'exported')), ('activity', '.MainActivity', 'true'))
        filters = main.findall('intent-filter')
        self.assertEqual(len(filters), 1)
        self.assertEqual([a(e, 'name') for e in filters[0].findall('action')], ['android.intent.action.MAIN'])
        self.assertEqual([a(e, 'name') for e in filters[0].findall('category')], ['android.intent.category.LAUNCHER'])
        self.assertEqual(filters[0].findall('data'), [])
        for el in components:
            if el is not main:
                self.assertEqual(a(el, 'exported'), 'false', a(el, 'name'))
                self.assertEqual(el.findall('intent-filter'), [], a(el, 'name'))
        self.assertEqual(self.app.findall('provider') + self.app.findall('service') + self.app.findall('receiver'), [])

    def test_queries_list_windows_app_and_rdp_links(self):
        queries = self.root.findall('queries')
        self.assertEqual(len(queries), 1)
        self.assertEqual([a(p, 'name') for p in queries[0].findall('package')], [WINDOWS_APP])
        intents = queries[0].findall('intent')
        self.assertEqual(len(intents), 1)
        self.assertEqual([a(e, 'name') for e in intents[0].findall('action')], ['android.intent.action.VIEW'])
        self.assertEqual([a(e, 'scheme') for e in intents[0].findall('data')], ['rdp'])

    def test_version_and_sdk_come_from_the_build(self):
        self.assertIsNone(a(self.root, 'versionCode'))
        self.assertEqual(self.root.findall('uses-sdk'), [])
        self.assertEqual(assigned(BUILD, 'PACKAGE'), self.root.get('package'))
        self.assertEqual((assigned(BUILD, 'VERSION_CODE'), assigned(BUILD, 'VERSION_NAME')), (1, '0.1.0'))
        self.assertEqual((assigned(BUILD, 'MIN_SDK'), assigned(BUILD, 'TARGET_SDK')), (26, 35))
        self.assertEqual((assigned(BUILD, 'PLATFORM'), assigned(BUILD, 'JAVA_RELEASE')), ('android-35', '11'))


class Code(unittest.TestCase):
    def test_framework_imports_only(self):
        clis = [os.path.join(ROOT, 'tests', 'android', f) for f in ('LinkCheckCli.java', 'LaunchChoiceCli.java')]
        for path in java_sources() + clis:
            imports = re.findall(r'^\s*import\s+(?:static\s+)?([\w.]+)', read(path), flags=re.M)
            for name in imports:
                self.assertTrue(name.startswith(('android.', 'java.')), '%s imports %s' % (path, name))
        for name in PURE:
            pure = re.findall(r'^\s*import\s+([\w.]+)', read(os.path.join(SRC, name)), flags=re.M)
            self.assertTrue(all(n.startswith('java.') for n in pure), (name, pure))
            self.assertNotIn('android', code_only(read(os.path.join(SRC, name))), name)
            self.assertNotIn('LinkStore', code_only(read(os.path.join(SRC, name))), name)

    def test_nothing_logs_shares_or_sends(self):
        banned = (r'\bLog\s*\.', r'\bSystem\s*\.\s*(out|err)\b', r'printStackTrace', r'\bjava\.net\b',
                  r'\bURL(Connection)?\b', r'\bSocket\b', r'ACTION_SEND', r'ClipboardManager', r'ClipData',
                  r'WebView', r'createChooser', r'\bandroid\.util\b', r'setEnabled\s*\(\s*false', r'MODE_WORLD',
                  r'getExternal', r'putExtra\s*\(\s*Intent\.EXTRA_TEXT')
        for path in java_sources():
            code = code_only(read(path))
            # URI is a value object here; the unwired client delegates all I/O to an injected adapter.
            if os.path.basename(path) == 'MeterTransport.java':
                code = code.replace('import java.net.URI;', '')
            for pattern in banned:
                self.assertIsNone(re.search(pattern, code), '%s matches %s' % (path, pattern))

    def test_the_link_is_private(self):
        store = code_only(read(os.path.join(SRC, 'LinkStore.java')))
        self.assertIn('Context.MODE_PRIVATE', store)
        self.assertEqual(re.findall(r'MODE_\w+', store), ['MODE_PRIVATE'])
        for path in java_sources():
            if not path.endswith('LinkStore.java'):
                self.assertNotIn('getSharedPreferences', read(path), path)

    def test_the_button_never_disables(self):
        for name in ('activity_main.xml', 'activity_set_link.xml'):
            text = read(os.path.join(RES, 'layout', name))
            self.assertNotIn('android:enabled', text, name)
            self.assertNotIn('android:clickable="false"', text, name)

    def test_tap_resolves_catches_and_falls_back(self):
        main = code_only(read(os.path.join(SRC, 'MainActivity.java')))
        for needed in ('Intent.ACTION_VIEW', 'resolveActivity', 'ActivityNotFoundException',
                       'getLaunchIntentForPackage', 'STORE_APP', 'STORE_WEB', 'LaunchChoice.tap('):
            self.assertIn(needed, main)
        self.assertEqual(java_constant(os.path.join(SRC, 'MainActivity.java'), 'WINDOWS_APP'), WINDOWS_APP)
        # Only Windows App gets the link: pinned before the resolve, opened in the lower-case form Android matches,
        # which LaunchChoice.tap makes only after checkForApp passed.
        self.assertIn('view.setPackage(WINDOWS_APP)', main)
        self.assertLess(main.index('view.setPackage(WINDOWS_APP)'), main.index('view.resolveActivity'))
        remote = method_body(read(os.path.join(SRC, 'MainActivity.java')), 'remote')
        self.assertEqual(re.findall(r'Uri\.parse\(([^)]*)\)', remote), ['tap.uri'])
        self.assertLess(main.index('tap.action != LaunchChoice.HAND_OFF'), main.index('Uri.parse(tap.uri)'))
        choice = code_only(read(os.path.join(SRC, 'LaunchChoice.java')))
        tap = body_after(read(os.path.join(SRC, 'LaunchChoice.java')), 'static Tap tap(int answer, String link, Rules')
        self.assertIn('rules.checkForApp(link)', tap)
        self.assertLess(tap.index('rules.checkForApp(link)'), tap.index('rules.canonical(link)'))
        self.assertLess(tap.index('NOT_OPENED'), tap.index('link == null'))  # a No needs no link
        self.assertNotIn('Uri', choice)
        self.assertIn('HANDED_OFF', main)
        set_link = code_only(read(os.path.join(SRC, 'SetLinkActivity.java')))
        for needed in ('LaunchChoice.save(input.getText().toString())', 'LinkStore.save(this, check.link)',
                       'onSaveInstanceState',
                       'onNewIntent', 'setRecentsScreenshotEnabled(false)', 'Build.VERSION_CODES.TIRAMISU'):
            self.assertIn(needed, set_link)

    def test_every_link_check_call_from_the_screens_goes_through_the_boundary(self):
        """LinkCheck compiles ICU patterns in its static initializer; if that fails, any call into it throws
        ExceptionInInitializerError, then NoClassDefFoundError. The screens never call it: the tap and Save go
        through LaunchChoice.guarded, which fails closed on RuntimeException, LinkageError and StackOverflowError
        only (an OutOfMemoryError is the VM's and goes on up)."""
        main = code_only(read(os.path.join(SRC, 'MainActivity.java')))
        set_link = code_only(read(os.path.join(SRC, 'SetLinkActivity.java')))
        # MainActivity names LinkCheck once, for RULES: a compile-time constant javac inlines, so it never runs the
        # class's initializer. SetLinkActivity does not name it at all.
        self.assertEqual(re.findall(r'\bLinkCheck\b[.:\w]*', main), ['LinkCheck.RULES'])
        self.assertIsNone(re.search(r'\bLinkCheck\b', set_link))
        self.assertRegex(code_only(read(os.path.join(SRC, 'LinkCheck.java'))),
                         r'public static final int RULES = \d+;')
        self.assertEqual(main.count('LaunchChoice.tap('), 1)
        self.assertIn('LaunchChoice.tap(answer, link)', main)
        self.assertEqual(set_link.count('LaunchChoice.save('), 1)
        for name in sorted(os.path.basename(p) for p in java_sources()):
            code = code_only(read(os.path.join(SRC, name)))
            calls = re.findall(r'\bLinkCheck\s*(?:\.|::)\s*([a-z]\w*)\s*\(?', code)
            if name in ('LinkCheck.java', 'LaunchChoice.java', 'SelfTest.java'):
                continue
            self.assertEqual(calls, [], name)  # Ui, LinkStore and the activities never call into the check
        # In LaunchChoice, LinkCheck's methods are named only inside LINK_CHECK, and the tap and Save call that check
        # only inside guarded.
        choice_src = read(os.path.join(SRC, 'LaunchChoice.java'))
        choice = code_only(choice_src)
        rules_impl = body_after(choice_src, 'static final Rules LINK_CHECK = new Rules()')
        outside = choice.replace(rules_impl, '')
        self.assertEqual(re.findall(r'\bLinkCheck\s*\.\s*[a-z]\w*\s*\(', outside), [])
        self.assertEqual(sorted(re.findall(r'LinkCheck\.(\w+)\(', rules_impl)),
                         ['canonical', 'checkForApp', 'checkInput', 'fromInput'])
        for head in ('static Tap tap(int answer, String link, Rules', 'static Save save(String typed, Rules'):
            body = body_after(choice_src, head)
            guard = body_after(body, 'guarded(() -> ')
            self.assertGreater(guard.count('rules.'), 0, head)
            self.assertEqual(body.count('rules.'), guard.count('rules.'), head)
            self.assertEqual(body.count('guarded('), 1, head)
        self.assertIn('return tap(answer, link, LINK_CHECK);', choice)
        self.assertIn('return save(typed, LINK_CHECK);', choice)
        guarded = body_after(choice_src, 'static <T> T guarded(Supplier<T> call)')
        self.assertEqual(re.findall(r'catch\s*\(([^)]*)\)', guarded),
                         ['RuntimeException | LinkageError | StackOverflowError e'])
        for vm in ('Throwable', 'OutOfMemoryError', 'VirtualMachineError', 'catch (Error'):
            self.assertNotIn(vm, guarded)
        # A failed check sends nothing: the tap shows a note and the no-link Windows App button, then stops, before
        # the refusal and hand-off branches; Save shows its message and stores nothing.
        remote = method_body(read(os.path.join(SRC, 'MainActivity.java')), 'remote')
        failed = remote[remote.index('tap.action == LaunchChoice.CHECK_FAILED'):]
        failed = failed[:failed.index('return;')]
        self.assertIn('showNote(getString(R.string.check_failed_tap))', failed)
        self.assertIn('showFallback(TAP_PC)', failed)
        for banned in ('Uri', 'tap.uri', 'openSetLink', 'Intent'):
            self.assertNotIn(banned, failed)
        self.assertLess(remote.index('LaunchChoice.CHECK_FAILED'), remote.index('tap.action != LaunchChoice.HAND_OFF'))
        save = method_body(read(os.path.join(SRC, 'SetLinkActivity.java')), 'save')
        refused = save[save.index('if (check.checkFailed)'):]
        refused = refused[:refused.index('return;')]
        self.assertIn('showMessage(getString(R.string.check_failed_save), true)', refused)
        self.assertLess(save.index('check.checkFailed'), save.index('LinkStore.save('))
        self.assertLess(save.index('check.link == null'), save.index('LinkStore.save('))
        strings = {e.get('name'): e.text for e in ET.parse(os.path.join(RES, 'values', 'strings.xml')).getroot()}
        for name in ('check_failed_tap', 'check_failed_save'):
            self.assertIn('link check does not work on this phone', strings[name])
            self.assertNotIn('%', strings[name])  # never the link or a reason
        self.assertTrue(strings['check_failed_save'].startswith('Not saved:'))

    def test_the_link_field_stays_out_of_recents_and_capture(self):
        root = ET.parse(MANIFEST).getroot()
        set_link = [el for el in root.find('application').findall('activity') if a(el, 'name') == '.SetLinkActivity']
        self.assertEqual([a(el, 'launchMode') for el in set_link], ['singleTop'])
        fields = [el for el in ET.parse(os.path.join(RES, 'layout', 'activity_set_link.xml')).getroot().iter()
                  if el.tag == 'EditText']
        self.assertEqual([a(el, 'importantForContentCapture') for el in fields], ['no'])

    def test_every_activity_is_secure_before_its_content(self):
        """FLAG_SECURE on every API level (not gated like setRecentsScreenshotEnabled), before setContentView."""
        names = [a(el, 'name') for el in ET.parse(MANIFEST).getroot().find('application').findall('activity')]
        self.assertEqual(sorted(names), ['.MainActivity', '.SetLinkActivity'])
        declared = sorted(os.path.basename(p) for p in java_sources()
                          if re.search(r'\bextends\s+Activity\b', read(p)))
        self.assertEqual(declared, sorted(n[1:] + '.java' for n in names))
        for name in names:
            body = method_body(read(os.path.join(SRC, name[1:] + '.java')), 'onCreate')
            call = 'getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);'
            self.assertIn(call, body, name)
            head = body[:body.index(call)]
            self.assertLess(body.index(call), body.index('setContentView('), name)
            self.assertEqual(head.strip(), 'super.onCreate(state);', name)  # nothing, no if, before it
            self.assertNotIn('clearFlags', code_only(read(os.path.join(SRC, name[1:] + '.java'))), name)

    def test_only_the_two_activities_use_link_store(self):
        gen = load('fw_generate_link_fixtures_static', os.path.join(ROOT, 'tests', 'generate_link_fixtures.py'))
        sources = {os.path.basename(p): code_only(read(p)) for p in java_sources()}
        sources['LinkFixtures.java (generated)'] = code_only(gen.render())
        users = sorted(n for n, code in sources.items() if n != 'LinkStore.java' and re.search(r'\bLinkStore\b', code))
        self.assertEqual(users, sorted(ACTIVITIES))
        for name, code in sources.items():
            if name != 'LinkStore.java':
                for banned in ('getSharedPreferences', 'SharedPreferences', 'getPreferences', 'openFileOutput',
                               'getFilesDir', 'getCacheDir', 'SQLite'):
                    self.assertNotIn(banned, code, name)

    def test_self_test_runs_off_the_main_thread_and_never_disables(self):
        main_src = read(os.path.join(SRC, 'MainActivity.java'))
        start = method_body(main_src, 'startSelfTest')
        self.assertIn('new Thread(', start)
        self.assertIn('SelfTest.run(LinkFixtures.CASES, LinkFixtures.RULES)', start)
        self.assertIn('Looper.getMainLooper()', start)
        # The one run is inside the thread, guarded: anything thrown out of a thread ends an Android app.
        main_code = code_only(main_src)
        self.assertEqual(main_code.count('SelfTest.run('), 1)  # never on the main thread, in any method
        self.assertLess(start.index('new Thread('), start.index('try {'))
        self.assertLess(start.index('try {'), start.index('SelfTest.run('))
        guard = start[start.index('SelfTest.run('):start.index('main.post(')]
        self.assertRegex(guard, r'\}\s*catch\s*\(\s*Throwable\s+\w+\s*\)\s*\{\s*selfTest\s*=\s*SelfTest\.crashed\(\);')
        self.assertIn('startSelfTest();', method_body(main_src, 'onCreate'))
        self.assertIn('showSelfTest();', method_body(main_src, 'onResume'))  # the note survives a resume
        show = method_body(main_src, 'showSelfTest')
        self.assertIn('selfTestNote', show)
        for banned in ('R.id.remote', 'setEnabled', 'setClickable', 'setOnClickListener', 'finish('):
            self.assertNotIn(banned, show)
            self.assertNotIn(banned, start)
        # The button is touched once in the whole activity, to wire it; no helper or lifecycle method hides,
        # disables or unwires it.
        self.assertEqual(main_code.count('R.id.remote'), 1)
        self.assertRegex(main_code, r'findViewById\(R\.id\.remote\)\.setOnClickListener\(view -> remote\(\)\);')
        for pattern in (r'setClickable\s*\(\s*false', r'setEnabled\s*\(\s*false', r'setFocusable\s*\(\s*false'):
            self.assertIsNone(re.search(pattern, main_code), pattern)
        self_test = code_only(read(os.path.join(SRC, 'SelfTest.java')))
        self.assertIn('run(cases, rules, LinkCheck::validate)', self_test)
        # An Error is a failed row too (ICU failing a pattern, a regex overflowing the stack), never a crash.
        self.assertRegex(self_test, r'catch\s*\(\s*RuntimeException\s*\|\s*Error\s+\w+\s*\)')
        self.assertNotIn('checkForApp', self_test)  # the CRD refusal is no self-test failure
        self.assertIn('rules == LinkCheck.RULES', self_test)

    def test_the_question_is_asked_once_after_a_hand_off(self):
        main_src = read(os.path.join(SRC, 'MainActivity.java'))
        remote = method_body(main_src, 'remote')
        handoff = remote[remote.index('view.resolveActivity'):]
        self.assertIn('asking = LaunchChoice.ask(answer, true);', handoff)
        self.assertEqual(remote.count('LaunchChoice.ask('), 1)
        # Every tap takes the question away first, so a tap that hands nothing off (no Windows App, the check refused
        # or failed, no link) never leaves it beside a hint that contradicts it, for a No to be saved for good.
        start = remote[:remote.index('LaunchChoice.tap(')]
        self.assertIn('asking = false;', start)
        self.assertIn('ask.setVisibility(View.GONE);', start)
        self.assertNotIn('return', start)
        self.assertIn('state.putBoolean(STATE_ASKING, asking)', method_body(main_src, 'onSaveInstanceState'))
        self.assertIn('state.getBoolean(STATE_ASKING', method_body(main_src, 'onCreate'))
        answer = method_body(main_src, 'answer')
        self.assertLess(answer.index('LinkStore.saveChoice'), answer.index('asking = false'))
        self.assertIn('showFallback(TAP_PC)', answer)
        # After a No the tap opens Windows App with the "tap the PC" hint, never a URI, and needs no link.
        branch = remote[remote.index('tap.action == LaunchChoice.WINDOWS_APP'):remote.index('return;')]
        self.assertIn('showFallback(TAP_PC)', branch)
        self.assertIn('windowsAppOrNote()', branch)
        self.assertNotIn('Uri', branch)
        self.assertIn('answer == LaunchChoice.NOT_OPENED ? null : LinkStore.read(this)', remote)
        self.assertNotIn('Uri', method_body(main_src, 'openWindowsApp').replace('Uri.parse(STORE_APP)', '')
                         .replace('Uri.parse(STORE_WEB)', ''))
        resume = method_body(main_src, 'onResume')
        self.assertIn('LaunchChoice.NOT_OPENED', resume)  # no "set your link" nag after a No
        strings = {s.get('name'): s.text for s in ET.parse(os.path.join(RES, 'values', 'strings.xml')).getroot()}
        self.assertEqual(strings['ask_opened'], 'Did Windows App open your PC?')
        self.assertEqual(strings['fallback'], 'Open Windows App and tap your PC.')
        layout = ET.parse(os.path.join(RES, 'layout', 'activity_main.xml')).getroot()
        ids = {a(el, 'id') for el in layout.iter()}
        self.assertLessEqual({'@+id/ask', '@+id/ask_yes', '@+id/ask_no', '@+id/self_test', '@+id/about'}, ids)
        set_link = ET.parse(os.path.join(RES, 'layout', 'activity_set_link.xml')).getroot()
        self.assertIn('@+id/open_windows_app', {a(el, 'id') for el in set_link.iter()})
        self.assertIn('MainActivity.openWindowsApp(this)', code_only(read(os.path.join(SRC, 'SetLinkActivity.java'))))

    def test_about_shows_the_rules_constant(self):
        strings = {s.get('name'): s.text for s in ET.parse(os.path.join(RES, 'values', 'strings.xml')).getroot()}
        self.assertIn('%1$d', strings['about'])
        self.assertIsNone(re.search(r'\d', strings['about'].replace('%1$d', '')), strings['about'])
        main_src = code_only(read(os.path.join(SRC, 'MainActivity.java')))
        self.assertIn('getString(R.string.about, LinkCheck.RULES)', main_src)
        self.assertEqual(main_src.count('R.string.about'), 1)
        about = [el for el in ET.parse(os.path.join(RES, 'layout', 'activity_main.xml')).getroot().iter()
                 if a(el, 'id') == '@+id/about']
        self.assertEqual([a(el, 'text') for el in about], [None])  # set from the constant, never a typed number

    def test_only_known_urls(self):
        allowed = {STORE_WEB.split('?')[0], CRD_URL, XML_NS}
        for path in app_files():
            if path.endswith(('test_android_static.py', 'test_android_linkcheck.py', 'test_android_launch_choice.py')):
                continue
            for url in re.findall(r'https?://[^\s"\'<>)\\]*', read(path)):
                url = url.split('?')[0].rstrip('/.,;:')
                fixture = path == os.path.join(ROOT, 'tests', 'android', 'MeterTransportCli.java')
                fixture_url = fixture and re.fullmatch(
                    r'https?://(?:user@)?meter\.example\.test(?::\d+)?(?:/other)?(?:#x)?', url)
                ok = bool(fixture_url) or (url in allowed and (url != CRD_URL or path.endswith('LinkCheck.java')))
                self.assertTrue(ok, '%s has %s' % (path, url))
        main = read(os.path.join(SRC, 'MainActivity.java'))
        self.assertIn('"https://play.google.com/store/apps/details?id=" + WINDOWS_APP', main)
        self.assertIn('"market://details?id=" + WINDOWS_APP', main)

    def test_no_pc_status_words(self):
        """7A (docs/REMOTE.md): the phone never shows the PC's state."""
        words = re.compile(r'\b(online|offline|locked|unlocked|status|reachable|awake|asleep|is on|is off|ready'
                           r'|remote desktop on)\b', re.I)
        for res in ('values', 'values-night'):
            path = os.path.join(RES, res, 'strings.xml')
            if os.path.exists(path):
                for s in ET.parse(path).getroot():
                    self.assertIsNone(words.search(s.text or ''), '%s: %s' % (s.get('name'), s.text))

    def test_res_is_xml_only(self):
        for dp, dns, fns in os.walk(RES):
            for f in fns:
                self.assertTrue(f.endswith('.xml'), os.path.join(dp, f))
        self.assertTrue(os.path.isfile(os.path.join(RES, 'mipmap-anydpi', 'ic_launcher.xml')))


class BuildScript(unittest.TestCase):
    def test_standard_library_and_offline(self):
        tree = ast.parse(read(BUILD), feature_version=(3, 9))
        names = set()
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                names |= {n.name.split('.')[0] for n in node.names}
            elif isinstance(node, ast.ImportFrom):
                names.add((node.module or '').split('.')[0])
        self.assertLessEqual(names, STDLIB, names - STDLIB)
        docs = {id(n.body[0].value) for n in ast.walk(tree)
                if isinstance(n, (ast.Module, ast.FunctionDef)) and ast.get_docstring(n) is not None}
        strings = [n.value for n in ast.walk(tree)
                   if isinstance(n, ast.Constant) and isinstance(n.value, str) and id(n) not in docs]
        words = [n.id for n in ast.walk(tree) if isinstance(n, ast.Name)]
        words += [n.attr for n in ast.walk(tree) if isinstance(n, ast.Attribute)]
        for bad in ('http', 'ftp', 'sdkmanager', 'gradle', 'mvn', 'curl', 'wget', 'pip'):
            self.assertEqual([s for s in strings if bad in s.lower()], [], bad)
        for bad in ('urlopen', 'socket', 'urlretrieve', 'HTTPConnection'):
            self.assertNotIn(bad, words)

    def test_output_name_and_tools(self):
        text = read(BUILD)
        self.assertIn("APK_NAME = 'cuw-companion-%s.apk' % VERSION_NAME", text)
        self.assertIn("os.path.join(HERE, 'build')", text)
        for needed in ("'compile'", "'link'", "'--release'", "'--min-api'", "'zipalign'", "'apksigner'",
                       "'sign'", "'verify'", "('.bat',)", "('.exe',)", "'--min-sdk-version'", "'--target-sdk-version'",
                       "'--version-code'", "'--version-name'", 'ANDROID_SDK_ROOT', 'JAVA_HOME'):
            self.assertIn(needed, text)
        self.assertEqual(assigned(BUILD, 'DEBUG_ALIAS'), 'androiddebugkey')
        self.assertEqual(assigned(BUILD, 'DEBUG_PASS'), 'android')
        self.assertIn("UNSIGNED_NAME = 'cuw-companion-%s-unsigned.apk' % VERSION_NAME", text)
        self.assertIn("'--unsigned'", text)


class Files(unittest.TestCase):
    def test_lf_and_line_length(self):
        for path in app_files():
            with open(path, 'rb') as f:
                data = f.read()
            self.assertNotIn(b'\r', data, path)
            self.assertTrue(data.endswith(b'\n'), path)
            if path.endswith(('.py', '.java', '.xml')):
                for n, line in enumerate(data.decode('utf-8').split('\n'), 1):
                    self.assertLessEqual(len(line), 120, '%s:%d' % (path, n))

    def test_python_is_39(self):
        for path in app_files():
            if path.endswith('.py'):
                ast.parse(read(path), feature_version=(3, 9))

    def test_build_output_is_ignored(self):
        lines = [x.strip() for x in read(os.path.join(ROOT, '.gitignore')).splitlines()]
        self.assertIn('android/build/', lines)

    def test_docs_point_at_the_app(self):
        remote = read(os.path.join(ROOT, 'docs', 'REMOTE.md'))
        top = read(os.path.join(ROOT, 'README.md'))
        self.assertIn('android/README.md', top)
        self.assertNotIn('## What claude-usage-watch will add', remote)
        self.assertRegex(remote, r"(?i)won't show the PC's status|never shows the PC's status")
        self.assertIn('Did Windows App open your PC?', remote)
        readme = ' '.join(read(os.path.join(APP, 'README.md')).split())  # wrapped lines read as one
        for needed in ('build_apk.py', 'Install unknown apps', 'debug key', 'uninstall', 'docs/REMOTE.md',
                       '--unsigned', 'FLAG_SECURE', 'SKIP_DIRS', 'Did Windows App open your PC?', 'self-test'):
            self.assertIn(needed.lower(), readme.lower())


if __name__ == '__main__':
    unittest.main()
