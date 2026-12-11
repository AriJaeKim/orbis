"""Offline Android empty-state checks; no device, service or data connection."""
from pathlib import Path
import importlib.util
import unittest
from unittest import mock
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[1]
ANDROID = '{http://schemas.android.com/apk/res/android}'


class DashboardUiTests(unittest.TestCase):
    def test_build_flag_defaults_off_and_requires_opt_in(self):
        spec = importlib.util.spec_from_file_location('android_build', ROOT / 'android/build_apk.py')
        build = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(build)
        self.assertNotEqual(build.output_name(True, False), build.output_name(False, False))
        self.assertNotEqual(build.output_name(True, True), build.output_name(False, True))
        self.assertIn('-sample-unsigned.apk', build.output_name(True, False))
        for flag, expected in ((None, 'false'), (False, 'false'), (True, 'true')):
            writer = mock.mock_open()
            with mock.patch.object(build.os, 'makedirs'), mock.patch('builtins.open', writer):
                if flag is None:
                    build.generate_dashboard_build('fixture')
                else:
                    build.generate_dashboard_build('fixture', sample=flag)
            text = ''.join(call.args[0] for call in writer().write.call_args_list)
            self.assertIn('SAMPLE = ' + expected, text)
        with mock.patch.object(build, 'build') as run:
            self.assertEqual(build.main(['--unsigned']), 0)
            self.assertFalse(run.call_args.args[0].sample)
            self.assertEqual(build.main(['--unsigned', '--sample']), 0)
            self.assertTrue(run.call_args.args[0].sample)

    def test_offline_sources_are_unknown_and_remote_button_remains(self):
        layout = ET.parse(ROOT / 'android/res/layout/activity_main.xml').getroot()
        ids = {e.get(ANDROID + 'id') for e in layout.iter()}
        self.assertTrue({'@+id/remote', '@+id/usage_claude', '@+id/usage_codex'} <= ids)
        strings = {e.get('name'): ''.join(e.itertext()) for e in
                   ET.parse(ROOT / 'android/res/values/strings.xml').getroot()}
        for key in ('usage_claude_unknown', 'usage_codex_unknown'):
            self.assertGreaterEqual(strings[key].count('unknown'), 2)
        self.assertIn('not combined', strings['usage_shared_note'])
        self.assertIn('No usage source is connected', strings['usage_offline'])
        self.assertIn('Example only', strings['usage_example_title'])
        self.assertIn('@+id/usage_sample_cards', ids)
        for element in layout.iter():
            if element.get(ANDROID + 'id') in ('@+id/usage_claude', '@+id/usage_codex'):
                name = element.get(ANDROID + 'id').split('/')[-1]
                self.assertEqual(element.get(ANDROID + 'text'), '@string/' + name + '_unknown')
            if element.get(ANDROID + 'id') in ('@+id/usage_sample_cards', '@+id/usage_example_heading'):
                self.assertEqual(element.get(ANDROID + 'visibility'), 'gone')
        sample = (ROOT / 'android/src/cuw/companion/DashboardSample.java').read_text(encoding='utf-8')
        self.assertIn('PhoneMeterView.prepare', sample)
        self.assertNotIn('"Stale"', sample)
        self.assertNotIn('Gemini', sample)
        activity = (ROOT / 'android/src/cuw/companion/MainActivity.java').read_text(encoding='utf-8')
        self.assertIn('PhoneMeterCards.mountSamples(cards)', activity)
        spec = importlib.util.spec_from_file_location('android_static', ROOT / 'tests/test_android_static.py')
        static = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(static)
        on_create = static.method_body(activity, 'onCreate')
        guarded = static.body_after(on_create, 'if (DashboardBuild.SAMPLE)')
        self.assertIn('renderUsageExamples()', guarded)
        self.assertEqual(guarded.count('setVisibility(View.VISIBLE)'), 2)
        self.assertEqual(on_create.count('renderUsageExamples()'), 1)
        cards = (ROOT / 'android/src/cuw/companion/PhoneMeterCards.java').read_text(encoding='utf-8')
        self.assertIn('(synthetic sample)', cards)
        self.assertNotIn('R.string.usage_gemini_example', cards)
        self.assertIn('not your readings', strings['phone_sample_warning'])


if __name__ == '__main__':
    unittest.main()
