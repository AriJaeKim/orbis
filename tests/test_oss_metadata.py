"""Unit tests for open-source discovery and funding metadata files."""

import importlib.util
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[1]
_GUARD_SPEC = importlib.util.spec_from_file_location(
    "test_oss_privacy_guard",
    Path(__file__).resolve().with_name("test_oss_privacy_guard.py"),
)
privacy_guard = importlib.util.module_from_spec(_GUARD_SPEC)
_GUARD_SPEC.loader.exec_module(privacy_guard)
FUNDING_PATH = ROOT / ".github" / "FUNDING.yml"
LLMS_PATH = ROOT / "llms.txt"
EMAIL_PATTERN = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")


class OssMetadataTests(unittest.TestCase):
    def test_files_exist_and_valid_utf8(self):
        for path in (FUNDING_PATH, LLMS_PATH):
            self.assertTrue(path.is_file(), f"Missing required OSS metadata file: {path}")
            raw = path.read_bytes()
            self.assertGreater(len(raw.strip()), 0, f"Empty metadata file: {path}")
            self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), f"Unexpected UTF-8 BOM in {path}")
            raw.decode("utf-8", errors="strict")

    def test_funding_yml_structure_and_no_private_leaks(self):
        text = FUNDING_PATH.read_text(encoding="utf-8")
        self.assertIn("github: [AriJaeKim]", text)
        self.assertIsNone(EMAIL_PATTERN.search(text), "FUNDING.yml must not contain email addresses")

    def test_llms_txt_sections_and_links(self):
        text = LLMS_PATH.read_text(encoding="utf-8")
        self.assertTrue(text.startswith("# Orbis"), "llms.txt must start with '# Orbis'")
        self.assertIn("## Key Documentation", text)
        self.assertIn("## License", text)
        self.assertIn("## Funding & Sponsorship", text)
        self.assertIn(".github/FUNDING.yml", text)
        self.assertIsNone(EMAIL_PATTERN.search(text), "llms.txt must not contain email addresses")

        for rel_target in re.findall(r"\[[^\]]+\]\(([^)]+)\)", text):
            if rel_target.startswith(("http://", "https://")):
                continue
            target_path = ROOT / rel_target
            self.assertTrue(target_path.exists(), f"Broken relative link in llms.txt: {rel_target}")

    def test_metadata_passes_oss_privacy_guard(self):
        for rel_path, full_path in (
            (b".github/FUNDING.yml", FUNDING_PATH),
            (b"llms.txt", LLMS_PATH),
        ):
            data = full_path.read_bytes()
            found = list(privacy_guard.findings(data, rel_path))
            path_found = list(privacy_guard.tracked_path_findings(rel_path))
            self.assertEqual(found, [], f"Privacy guard findings in {rel_path.decode()}: {found}")
            self.assertEqual(path_found, [], f"Privacy guard path findings for {rel_path.decode()}: {path_found}")


if __name__ == "__main__":
    unittest.main()
