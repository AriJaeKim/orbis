"""Keep personal actor labels out of public provider documentation and UI copy."""
from pathlib import Path
import re
import unittest

ROOT = Path(__file__).resolve().parents[1]
PERSONAL_NAME = re.compile(r'(?<![a-z0-9])(?:ariel|mai|neon|c-watchdog)(?![a-z0-9])', re.I)
# C is also a valid roster prefix, a Windows drive, and a Git flag. Match actor references and UI labels.
ACTOR_C = re.compile(r"""(?<!\w)C(?:['’]s\b| (?:posts|replies|asks|said|assigns|can|can't)\b)""")

PERSONA_TC = re.compile(r'/tc(?![a-z0-9])', re.I)


def personal_label(text):
    # Model identifiers and the visual theme label are independent of actor names.
    text = re.sub(r'\b(?:gemini-4-neon|neon-cyber|Neon Cyber avatar)\b', '', text)
    return any(pattern.search(text) for pattern in (PERSONAL_NAME, ACTOR_C, PERSONA_TC))


class CommercialNames(unittest.TestCase):
    def test_name_scan_catches_reintroduced_labels(self):
        for text in ('Claude/TC', 'C posts an ask', 'Codex/Mai', 'NEON'):
            self.assertTrue(personal_label(text))

    def test_release_modules_contain_no_personal_names(self):
        paths = [ROOT / 'docs/PROVIDERS_SCHEMA.md', *sorted((ROOT / 'desktop/src').rglob('*.tsx'))]
        self.assertGreater(len(paths), 1)
        for path in paths:
            if '.test.' in path.name:
                continue
            for number, line in enumerate(path.read_text(encoding='utf-8').splitlines(), 1):
                self.assertFalse(personal_label(line), f'{path.relative_to(ROOT)}:{number}')
