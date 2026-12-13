"""Exercise the POSIX installer against offline Darwin release fixtures."""
import hashlib
import io
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
SH = shutil.which("sh")
if os.name == "nt" and not SH:
    git_sh = Path(os.environ["ProgramFiles"]) / "Git" / "bin" / "sh.exe"
    if git_sh.is_file():
        SH = str(git_sh)

# Use shell functions so the tests also run in Git Bash without WSL. The
# installer must use BSD-style templates and the shasum fallback.
FIXTURES = r"""
uname() { case "$1" in -s) echo Darwin;; -m) echo "$ARCH";; esac; }
command() {
  if [ "$1" = -v ] && [ "$2" = sha256sum ]; then return 1; fi
  (unset -f command; command "$@")
}
mktemp() {
  case "$*" in *XXXXXXXX) command mktemp "$@";; *) exit 71;; esac
}
curl() {
  case "$1" in
    -fsSLI) return 1;;
  esac
  while [ "$1" != -o ]; do shift; done
  case "$3" in
    */releases/latest) echo '{"tag_name":"v1.2.3"}' > "$2";;
    *) cp "./${3##*/}" "$2";;
  esac
}
shasum() {
  [ "$1" = -a ] && [ "$2" = 256 ] || exit 72
  echo "$3" > shasum.called
  if [ -x /usr/bin/shasum ]; then /usr/bin/shasum "$@"; else /usr/bin/sha256sum "$3"; fi
}
"""


@unittest.skipUnless(SH, "POSIX shell required")
class MacInstallTests(unittest.TestCase):
    def install(self, root, arch, *args):
        env = {k: v for k, v in os.environ.items() if not k.startswith("ORBIS_")}
        env.update(ARCH=arch, HOME=".", TMPDIR="./temp files", ORBIS_INSTALL_DIR="./Orbis' bin")
        (root / "temp files").mkdir()
        return subprocess.run([SH, "-s", "--", *args], cwd=root, env=env,
                              input=FIXTURES + (ROOT / "install.sh").read_text(encoding="utf8"),
                              text=True, capture_output=True, timeout=30)

    def release(self, root, arch, corrupt=False):
        name = f"fleet-watch-v1.2.3-macos-{arch}.tar.gz"
        with tarfile.open(root / name, "w:gz") as tar:
            for binary in ("fleet-watch", "fw-daemon", "fw-hook-shim", "fw-mcp"):
                info = tarfile.TarInfo("bundle/" + binary)
                content = b'#!/bin/sh\necho "$@" > ' + binary.encode() + b'.called\n'
                info.size = len(content)
                tar.addfile(info, io.BytesIO(content))
        digest = hashlib.sha256((root / name).read_bytes()).hexdigest()
        (root / "SHA256SUMS.txt").write_bytes(f"{'0'*64 if corrupt else digest}  {name}\n".encode())

    def test_release_steps_match_installer_archives(self):
        # Execute the release loop with stand-ins for Xcode and the compiler.
        # Keep the real archive creation, paths and checksum verification.
        bash = Path(SH).with_name("bash.exe" if os.name == "nt" else "bash")
        if not bash.is_file():
            self.skipTest("release workflow requires Bash")
        workflow = (ROOT / ".github/workflows/release.yml").read_text(encoding="utf8")
        loop = workflow.split("Build and checksum native archives", 1)[1]
        loop = loop.split("run: |", 1)[1].split("      - name:", 1)[0]
        fixture = r"""
set -eu
export RELEASE_TAG=v1.2.3
touch LICENSE NOTICE
cargo() {
  while [ "$1" != --target ]; do shift; done
  case "$2" in aarch64-apple-darwin|x86_64-apple-darwin) ;; *) exit 73;; esac
  mkdir -p "rust/target/$2/release"
  for name in fw-daemon fleet-watch fw-hook-shim fw-mcp; do
    echo "$2" > "rust/target/$2/release/$name"
  done
}
node() {
  [ "$1" = "tools/release-cargo.cjs" ]
  shift
  cargo "$@"
}
lipo() {
  [ "$2" = "-verify_arch" ]
  [ "$(cat "$1")" = "${3/arm64/aarch64}-apple-darwin" ]
}
if ! command -v shasum >/dev/null; then
  shasum() { sha256sum "$3"; }
fi
"""
        with tempfile.TemporaryDirectory() as tmp:
            result = subprocess.run([bash], input=fixture + loop, cwd=tmp,
                                    text=True, capture_output=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stderr)
            for arch in ("arm64", "x86_64"):
                archive = Path(tmp) / "release-out" / f"fleet-watch-v1.2.3-macos-{arch}.tar.gz"
                checksum = Path(str(archive) + ".sha256").read_text().split()
                self.assertEqual(checksum[0], hashlib.sha256(archive.read_bytes()).hexdigest())
                self.assertEqual(checksum[1].lstrip("*"), archive.name)
                with tarfile.open(archive) as tar:
                    self.assertTrue({"fw-daemon", "fleet-watch", "fw-hook-shim", "fw-mcp"}
                                    <= {Path(name).name for name in tar.getnames()})

    def test_archives_and_shell_guidance(self):
        for arch, asset in (("arm64", "arm64"), ("aarch64", "arm64"), ("x86_64", "x86_64")):
            with self.subTest(arch=arch), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self.release(root, asset)
                result = self.install(root, arch)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn(f"macos-{asset}.tar.gz", (root / "shasum.called").read_text())
                for hint in ("~/.zshrc", "~/.bash_profile", "/opt/homebrew/bin"):
                    self.assertIn(hint, result.stdout)
                export = next(l.strip() for l in result.stdout.splitlines() if "export PATH=" in l)
                path = subprocess.check_output([SH, "-c", export + '; printf "%s" "$PATH"'], text=True)
                self.assertTrue(path.startswith("./Orbis' bin:"), path)
                self.assertFalse((root / "fw-daemon.called").exists())
                self.assertEqual(list((root / "temp files").iterdir()), [])

    def test_opt_in_and_no_path(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.release(root, "arm64")
            result = self.install(root, "arm64", "--install-service", "--no-path")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((root / "fw-daemon.called").read_text().strip(), "--install-service")
            self.assertNotIn("export PATH=", result.stdout)

    def test_mismatch_blocks_extraction_and_service(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.release(root, "x86_64", corrupt=True)
            result = self.install(root, "x86_64", "--install-service")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("SHA-256 mismatch", result.stderr)
            self.assertFalse((root / "Orbis' bin").exists())
            self.assertFalse((root / "fw-daemon.called").exists())
