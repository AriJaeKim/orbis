"""The dashboard page followed by its bundles, for tests that look for code in either."""
from pathlib import Path

from tools.atlas_sources import read_stitched_index

ROOT = Path(__file__).resolve().parents[2]
WEB = ROOT / "web"


def dashboard_source() -> str:
    files = sorted((WEB / "assets/bundles").rglob("*.*"))
    return "\n".join([read_stitched_index(ROOT),
                      *(file.read_text(encoding="utf-8") for file in files if file.is_file())])
