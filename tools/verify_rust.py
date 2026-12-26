"""Run the daemon dependency guard and Cargo as one supervised CORE check."""
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def main():
    check = subprocess.run(
        [sys.executable, "-I", "-B", "-X", "utf8", "tools/scc_ratchet.py", "--check"],
        cwd=ROOT, check=False,
    )
    if check.returncode:
        return check.returncode
    # Run from rust/ so that Cargo discovers the workspace linker configuration.
    return subprocess.run(
        ["cargo", "test", "--workspace", "--locked"], cwd=ROOT / "rust", check=False,
    ).returncode


if __name__ == "__main__":
    sys.exit(main())
