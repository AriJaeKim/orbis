"""Offline E3d lifecycle scenarios on the JVM; no Android or live transport."""
from pathlib import Path
import re
import subprocess
import tempfile
import unittest
from test_phone_meter_wire import ROOT, NO_WINDOW, jdk

SRC = ROOT / 'android/src/cuw/companion'

@unittest.skipIf(jdk() is None, 'JDK unavailable')
class MeterLifecycleTest(unittest.TestCase):
    def test_deterministic_lifecycle(self):
        compiler, java = jdk()
        with tempfile.TemporaryDirectory(prefix='fw-e3d-') as temp:
            sources = [SRC / name for name in ('MeterEnvelope.java', 'MeterClock.java', 'MeterLifecycle.java')]
            sources.append(ROOT / 'tests/android/MeterLifecycleCli.java')
            build = subprocess.run([compiler, '--release', '17', '-encoding', 'UTF-8', '-Xlint:all', '-Werror',
                                    '-d', temp, *map(str, sources)], capture_output=True, text=True,
                                   timeout=60, creationflags=NO_WINDOW)
            self.assertEqual(build.returncode, 0, build.stdout + build.stderr)
            result = subprocess.run([java, '-cp', temp, 'cuw.companion.MeterLifecycleCli'],
                                    capture_output=True, text=True, timeout=30, creationflags=NO_WINDOW)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(result.stdout.strip(), 'OK')

    def test_unwired_and_platform_independent(self):
        code = re.sub(r'/\*.*?\*/|//[^\n]*', '', (SRC / 'MeterLifecycle.java').read_text(encoding='utf-8'), flags=re.S)
        for token in ('android.', 'System.', 'Thread', 'Timer', 'Socket', 'HttpClient'):
            self.assertNotIn(token, code)
        self.assertNotIn('MeterLifecycle', (SRC / 'MainActivity.java').read_text(encoding='utf-8'))
