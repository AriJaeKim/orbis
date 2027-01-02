"""Regression checks for #fwModelSheet stylesheet loading and surface-layer isolation."""

from pathlib import Path
import re
import sys
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(REPO_ROOT))
try:
    from tools.atlas_sources import read_stitched_index
finally:
    sys.path.pop(0)


class ModelSheetCssTests(unittest.TestCase):
    def test_index_loads_model_sheet_css_root_relative(self) -> None:
        html = read_stitched_index(REPO_ROOT)
        bundle = "assets/styles/chat-main-design-system-b.css"
        self.assertIn(
            f'<link id="fwChatMainDesignSystemCssB" rel="stylesheet" href="{bundle}">',
            html,
        )
        css = (REPO_ROOT / "web" / bundle).read_text(encoding="utf-8")
        css = re.sub(r"/\*.*?\*/", "", css, flags=re.DOTALL)
        self.assertRegex(
            css,
            r'\A(?:\s*@import\s+[^;]+;)*\s*'
            r'@import url\("/assets/styles/model-sheet-and-mobile-fix\.css"\);',
        )
        self.assertTrue((REPO_ROOT / "web/assets/styles/model-sheet-and-mobile-fix.css").is_file())

    def test_surface_parity_layers_do_not_box_model_sheet_rows_or_groups(self) -> None:
        parity_a = (REPO_ROOT / "web/assets/styles/theme-surface-parity-20261211-a.css").read_text(encoding="utf-8")
        parity_b = (REPO_ROOT / "web/assets/styles/theme-surface-parity-20261211-b.css").read_text(encoding="utf-8")

        self.assertIn(':root[data-fw-surface="transparent"] body details:not(:where(#fwModelSheet details)),', parity_a)
        self.assertNotIn(':root[data-fw-surface="transparent"] body details,', parity_a)

        ultra_clear = parity_b.split("@layer ultra-clear", 1)[1]
        self.assertNotIn(".fw-ms-card", ultra_clear)
        self.assertIn("details:not(#fwModelSheet details)", ultra_clear)
        self.assertIsNone(re.search(r",\s*details\s*,", ultra_clear))

    def test_model_sheet_css_keeps_flex_row_and_block_subtitle_rules(self) -> None:
        css = (REPO_ROOT / "web/assets/styles/model-sheet-and-mobile-fix.css").read_text(encoding="utf-8")
        for needle in (
            "#fwModelSheet details {",
            ".fw-ms-row {",
            ".fw-ms-card {",
            ".fw-ms-monogram {",
            ".fw-ms-sub { display: block;",
            ".fw-ms-default {",
        ):
            self.assertIn(needle, css)


if __name__ == "__main__":
    unittest.main()
