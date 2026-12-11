"""E3c Android transport scenarios with injected dependencies and no network."""
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from test_phone_meter_wire import NO_WINDOW, ROOT, jdk


SRC = ROOT / 'android/src/cuw/companion'


@unittest.skipIf(jdk() is None, 'JDK unavailable; Android transport fixtures skipped')
class AndroidPhoneMeterTransport(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        compiler, cls.java = jdk()
        classes = tempfile.TemporaryDirectory(prefix='fw-e3c-android-')
        cls.addClassCleanup(classes.cleanup)
        cls.classes = Path(classes.name)
        sources = [SRC / name for name in ('MeterEnvelope.java', 'MeterClock.java', 'MeterTransport.java')]
        sources.append(ROOT / 'tests/android/MeterTransportCli.java')
        result = subprocess.run([compiler, '--release', '11', '-encoding', 'UTF-8', '-Xlint:all', '-Werror',
                                 '-d', str(cls.classes), *map(str, sources)], capture_output=True, text=True,
                                timeout=60, creationflags=NO_WINDOW)
        if result.returncode:
            raise AssertionError('javac failed:\n' + result.stdout + result.stderr)

    def scenario(self, name):
        result = subprocess.run([self.java, '-cp', str(self.classes), 'cuw.companion.MeterTransportCli', name],
                                capture_output=True, text=True, timeout=30, creationflags=NO_WINDOW)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.strip(), 'OK')

    def test_request_contract_and_same_revision_nonrenewal(self):
        self.scenario('valid')

    def test_bad_tls_and_credentials_fail_before_sending(self):
        self.scenario('tls')

    def test_denial_and_redirect_clear_without_body_read_or_retry(self):
        self.scenario('denial')

    def test_headers_body_size_and_framing(self):
        self.scenario('headers')

    def test_adapter_errors_timeout_and_clock_rollback(self):
        self.scenario('failure')

    def test_disconnect_replay_overlap_and_restart(self):
        self.scenario('replay')


class AndroidPhoneMeterTransportScope(unittest.TestCase):
    def test_client_has_no_live_adapter_or_activity_wiring(self):
        source = (SRC / 'MeterTransport.java').read_text(encoding='utf-8')
        code = re.sub(r'/\*.*?\*/|//[^\n]*', '', source, flags=re.S)
        for token in ('android.', 'openConnection', 'Socket', 'HttpClient', 'System.', 'Timer', 'Thread'):
            self.assertNotIn(token, code)
        self.assertNotIn('MeterTransport', (SRC / 'MainActivity.java').read_text(encoding='utf-8'))
        self.assertNotIn('uses-permission', (ROOT / 'android/AndroidManifest.xml').read_text(encoding='utf-8'))
