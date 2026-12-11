"""tests/support/private_names.py: hashed private-name leak checks match names inside longer words, in any case."""
import hashlib
import os
import sys
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, ROOT)
from tests.support.private_names import PRIVATE_NAME_DIGESTS, mentions_private_name  # noqa: E402

SYNTHETIC = {hashlib.sha256(b'acmecorp').hexdigest(): len('acmecorp')}


class MentionsPrivateName(unittest.TestCase):
    def test_matches_whole_word_slug_and_longer_word_in_any_case(self):
        for text in ('AcmeCorp', 'see acmecorp-integrations/packages', 'path\\AcmeCorpHack\\x', 'x ACMECORP y'):
            self.assertTrue(mentions_private_name(text, SYNTHETIC), text)

    def test_ignores_split_or_unrelated_text(self):
        for text in ('', 'acme corp', 'acme-corp', 'acmecor', 'sample-app'):
            self.assertFalse(mentions_private_name(text, SYNTHETIC), text)

    def test_default_list_is_hashed_and_clean_text_passes(self):
        self.assertTrue(PRIVATE_NAME_DIGESTS)
        for digest, size in PRIVATE_NAME_DIGESTS.items():
            self.assertRegex(digest, r'^[0-9a-f]{64}$')
            self.assertGreater(size, 0)
        self.assertFalse(mentions_private_name('example-org/sample-app: a fictional repository'))


if __name__ == '__main__':
    unittest.main()
