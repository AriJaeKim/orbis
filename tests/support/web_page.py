"""The dashboard page followed by its bundles, for tests that look for code in either."""
from pathlib import Path

WEB = Path(__file__).resolve().parents[2] / "web"


def dashboard_source() -> str:
    files = [WEB / "index.html", *sorted((WEB / "assets/bundles").rglob("*.*"))]
    return "\n".join(file.read_text(encoding="utf-8") for file in files if file.is_file())
