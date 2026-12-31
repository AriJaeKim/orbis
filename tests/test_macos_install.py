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
    -fsSLI) echo "https://github.com/example/repo/releases/tag/v9.9.9"; return 22;;
  esac
  while [ "$1" != -o ]; do shift; done
  case "$3" in
    */releases/latest) [ "$2" = - ] || return 74; echo '{"tag_name":"v1.2.3"}';;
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
    def install(self, root, arch, *args, inject="", script=None):
        env = {k: v for k, v in os.environ.items() if not k.startswith("ORBIS_")}
        env.update(ARCH=arch, HOME=".", TMPDIR="./temp files", ORBIS_INSTALL_DIR="./Orbis' bin")
        (root / "temp files").mkdir()
        if script is None:
            script = (ROOT / "install.sh").read_text(encoding="utf8")
        return subprocess.run([SH, "-s", "--", *args], cwd=root, env=env,
                              input=FIXTURES + inject + "\n" + script,
                              text=True, capture_output=True, timeout=30)

    def release(self, root, arch, corrupt=False, *, missing=None, cli_exit=0,
                cli_script=b"echo 'Fleet Watch 1.2.3 (fleet-watch, rust, macos/aarch64)'\n"):
        name = f"fleet-watch-v1.2.3-macos-{arch}.tar.gz"
        with tarfile.open(root / name, "w:gz") as tar:
            for binary in ("fleet-watch", "fw-daemon", "fw-hook-shim", "fw-mcp", "LICENSE", "NOTICE"):
                if binary == missing:
                    continue
                info = tarfile.TarInfo("bundle/" + binary)
                content = b'#!/bin/sh\necho "$@" > ' + binary.encode() + b'.called\n'
                if binary == "fleet-watch":
                    content += cli_script + f"exit {cli_exit}\n".encode()
                info.size = len(content)
                tar.addfile(info, io.BytesIO(content))
        digest = hashlib.sha256((root / name).read_bytes()).hexdigest()
        (root / "SHA256SUMS.txt").write_bytes(f"{'0'*64 if corrupt else digest}  {name}\n".encode())

    def check_rollback(self, *, inject="", missing=None, cli_exit=0, fresh=False, **fixture):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.release(root, "arm64", missing=missing, cli_exit=cli_exit, **fixture)
            target = root / "Orbis' bin"
            target.mkdir()
            # Include both upgrades and files that did not exist before the install.
            originals = {} if fresh else {
                name: f"old {name}\n".encode()
                for name in ("fleet-watch", "fw-daemon", "fw-hook-shim", "fw-mcp", "LICENSE", "unrelated")
            }
            for name, data in originals.items():
                (target / name).write_bytes(data)
            result = self.install(root, "arm64", "--version", "v1.2.3", "--install-service", inject=inject)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("SHA-256 verified", result.stdout, result.stderr)
            self.assertNotIn("installed to", result.stdout)
            self.assertFalse((root / "fw-daemon.called").exists())
            self.assertEqual({p.name for p in target.iterdir()}, set(originals), result.stderr)
            for name, data in originals.items():
                self.assertEqual((target / name).read_bytes(), data, name)
            self.assertEqual(list((root / "temp files").iterdir()), [])
            if cli_exit:
                self.assertEqual((root / "fleet-watch.called").read_text().strip(), "--version")
            return result

    def test_missing_last_binary_preserves_install(self):
        result = self.check_rollback(missing="fw-mcp", inject="mv() { exit 78; }")
        self.assertIn("missing required binary 'fw-mcp'", result.stderr)

    def test_copy_and_chmod_failures_leave_no_staged_files(self):
        for tool in ("cp", "chmod"):
            with self.subTest(tool=tool):
                # Fail after writing the last file, as a short copy might.
                inject = r"""
mv() { exit 78; }
TOOL() {
  command TOOL "$@" || return $?
  case "$*" in *fw-mcp*) echo "injected TOOL failure" >&2; return 75;; esac
}
""".replace("TOOL", tool)
                result = self.check_rollback(inject=inject)
                self.assertIn(f"injected {tool} failure", result.stderr)

    def test_failed_promotion_restores_previous_files(self):
        result = self.check_rollback(inject=r"""
mv() {
  for dest do :; done
  if [ "$dest" = "$INSTALL_DIR/fw-daemon" ]; then
    unset -f mv
    echo "injected promotion failure" >&2
    return 76
  fi
  command mv "$@"
}
""")
        self.assertIn("injected promotion failure", result.stderr)

    def test_signal_immediately_after_rename_restores_previous_files(self):
        for signal, status in (("TERM", 143), ("QUIT", 131), ("PIPE", 141)):
            with self.subTest(signal=signal):
                result = self.check_rollback(inject=r"""
mv() {
  for dest do :; done
  command mv "$@" || return $?
  if [ "$dest" = "$INSTALL_DIR/fw-daemon" ]; then
    unset -f mv
    kill -SIGNAL "$$"
  fi
}
""".replace("SIGNAL", signal))
                self.assertEqual(result.returncode, status, result.stderr)

    def test_overlapping_install_cannot_replace_files_or_unlock_owner(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / "Orbis' bin"
            target.mkdir()
            (target / "fleet-watch").write_bytes(b"original")
            (root / "second.sh").write_bytes(FIXTURES.encode() + (ROOT / "install.sh").read_bytes())
            # Run the contender synchronously inside the owner's smoke check.
            # Without exclusion, it succeeds just before the owner rolls back.
            self.release(root, "arm64", cli_exit=1, cli_script=b"""
if [ "${CONTENDER:-}" = 1 ]; then exit 0; fi
CONTENDER=1 sh ./second.sh --version v1.2.3 > second.log 2>&1
echo "$?" > second.status
if [ -d "$ORBIS_INSTALL_DIR/.orbis-install.lock" ]; then echo held > owner.status; fi
""")
            result = self.install(root, "arm64", "--version", "v1.2.3")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("--version failed", result.stderr)
            log = (root / "second.log").read_text()
            self.assertNotEqual((root / "second.status").read_text().strip(), "0", log)
            self.assertIn("lock", log)
            self.assertNotIn("Downloading", log)
            self.assertEqual((root / "owner.status").read_text().strip(), "held")
            self.assertEqual(list(target.iterdir()), [target / "fleet-watch"])
            self.assertEqual((target / "fleet-watch").read_bytes(), b"original")
            self.assertEqual(list((root / "temp files").iterdir()), [])

    def test_latest_contention_fails_before_any_network_request(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / "Orbis' bin"
            lock = target / ".orbis-install.lock"
            lock.mkdir(parents=True)
            result = self.install(root, "arm64", inject=r"""
curl() { echo curl >> network.called; return 7; }
wget() { echo wget >> network.called; return 7; }
""")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("cannot acquire install lock", result.stderr)
            self.assertRegex(result.stderr, r"If none is running, remove the leftover lock: rmdir '.*/\.orbis-install\.lock'")
            self.assertFalse((root / "network.called").exists())
            self.assertEqual(list(target.iterdir()), [lock])
            self.assertEqual(list((root / "temp files").iterdir()), [])

    def test_signal_during_lock_acquisition_releases_owned_lock(self):
        result = self.check_rollback(inject=r"""
mkdir() {
  command mkdir "$@" || return $?
  case "$*" in *.orbis-install.lock) kill -TERM "$$";; esac
}
""")
        self.assertEqual(result.returncode, 143, result.stderr)

    def test_losing_lock_race_does_not_remove_winners_lock(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.release(root, "arm64")
            result = self.install(root, "arm64", "--version", "v1.2.3", inject=r"""
mkdir() {
  # Another writer gets here between the preflight and the atomic mkdir.
  case "$*" in *.orbis-install.lock) command mkdir "$@" || return $?;; esac
  command mkdir "$@"
}
""")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("cannot acquire install lock", result.stderr)
            target = root / "Orbis' bin"
            self.assertEqual(list(target.iterdir()), [target / ".orbis-install.lock"])
            self.assertEqual(list((root / "temp files").iterdir()), [])

    def test_failed_version_rolls_back_before_success_or_service(self):
        for fresh in (False, True):
            with self.subTest(fresh=fresh):
                result = self.check_rollback(cli_exit=1, fresh=fresh)
                self.assertIn("--version", result.stderr)

    def test_invalid_successful_version_rolls_back(self):
        for script in (b"", b"echo 'Fleet Watch unknown'\n",
                       b"echo 'Fleet Watch 1.2.3 (fleet-watch, rust, macos/aarch64)'\necho junk\n"):
            with self.subTest(script=script):
                result = self.check_rollback(cli_script=script)
                self.assertIn("--version returned invalid output", result.stderr)

    def test_lost_recovery_files_never_delete_existing_destinations(self):
        for lost in ("old/fleet-watch", "."):
            with self.subTest(lost=lost), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                target = root / "Orbis' bin"
                target.mkdir()
                for name in ("fleet-watch", "fw-daemon"):
                    (target / name).write_bytes(b"original")
                self.release(root, "arm64")
                result = self.install(root, "arm64", "--install-service", inject=r"""
mv() {
  unset -f mv
  command mv "$@" || return $?
  command mv "LOST" ./displaced || return $?
  return 76
}
""".replace("LOST", "$STAGE_DIR" if lost == "." else f"$STAGE_DIR/{lost}"))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("rollback incomplete", result.stderr)
                self.assertTrue((target / "fleet-watch").read_bytes().startswith(b"#!/bin/sh"))
                self.assertEqual((target / "fw-daemon").read_bytes(), b"original")
                recovery = root / "displaced" if lost == "." else next(target.glob(".orbis-install.*"))
                self.assertEqual((recovery / "old/fw-daemon").read_bytes(), b"original")
                self.assertFalse((root / "fw-daemon.called").exists())

    def test_truncated_stream_does_not_start_install(self):
        script = (ROOT / "install.sh").read_text(encoding="utf8")
        call = script.rindex('main "$@"')
        for boundary, end, args in (
            ("mid-main", script.index("cli_ver="), ()),
            ("before invocation", call, ()),
            ("bare main", call + len("main"), ("--dry-run",)),
        ):
            with self.subTest(boundary=boundary), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                self.release(root, "arm64")
                result = self.install(root, "arm64", *args, script=script[:end])
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertNotIn("Downloading", result.stdout)
                self.assertFalse((root / "Orbis' bin").exists())
                self.assertFalse((root / "shasum.called").exists())

    def test_early_zero_exit_during_promotion_is_failure(self):
        result = self.check_rollback(inject='mv() { unset -f mv; command mv "$@"; exit 0; }')
        self.assertEqual(result.returncode, 1, result.stderr)

    def test_latest_dry_run_uses_no_files_when_redirect_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            result = self.install(root, "arm64", "--dry-run", inject=r"""
mktemp() { echo "unexpected mktemp" >&2; return 77; }
""")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("fleet-watch-v1.2.3-macos-arm64.tar.gz", result.stdout)
            self.assertNotIn("unexpected mktemp", result.stderr)
            self.assertEqual(list(root.rglob("*")), [root / "temp files"])

    def test_wget_only_dry_run_preserves_hsts_cache(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            cache = root / ".wget-hsts"
            cache.write_bytes(b"existing cache")
            result = self.install(root, "arm64", "--dry-run", inject=r"""
command() {
  if [ "$1" = -v ] && [ "$2" = curl ]; then return 1; fi
  (unset -f command; command "$@")
}
wget() {
  if [ "$1" = --help ]; then echo "  --no-hsts  disable HSTS"; return; fi
  case " $* " in *" --no-hsts "*) ;; *) echo changed > "$HOME/.wget-hsts";; esac
  while [ "$1" != -O ]; do shift; done
  [ "$2" = - ] || return 74
  echo '{"tag_name":"v2.0.1"}'
}
""")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn("fleet-watch-v2.0.1-macos-arm64.tar.gz", result.stdout)
            self.assertEqual(cache.read_bytes(), b"existing cache")
            self.assertEqual(set(root.rglob("*")), {cache, root / "temp files"})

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
                self.assertIn("CLI    : Fleet Watch 1.2.3", result.stdout)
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
            target = root / "Orbis' bin"
            target.mkdir()
            (target / "fleet-watch").write_bytes(b"previous version")
            result = self.install(root, "arm64", "--install-service", "--no-path")
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual((root / "fleet-watch.called").read_text().strip(), "--version")
            self.assertEqual({p.name for p in target.iterdir()},
                             {"fleet-watch", "fw-daemon", "fw-hook-shim", "fw-mcp", "LICENSE", "NOTICE"})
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

    def test_unset_home_without_install_dir_fails_with_clear_error(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            script = (ROOT / "install.sh").read_text(encoding="utf8")
            env = {k: v for k, v in os.environ.items() if not k.startswith("ORBIS_") and k != "HOME"}
            env["ARCH"] = "arm64"
            # MSYS/Git Bash repopulates HOME at startup, so unset it inside the shell too.
            result = subprocess.run([SH, "-s", "--", "--dry-run"], cwd=root, env=env,
                                    input=FIXTURES + "\nunset HOME\n" + script,
                                    text=True, capture_output=True, timeout=30)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("HOME is unset", result.stderr)
            self.assertNotIn("unbound variable", result.stderr)

    def test_install_dir_with_colon_or_newline_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            result = self.install(root, "arm64", "--dry-run", "--dir", "/tmp/a:b")
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("invalid install dir", result.stderr)
        # Pass newline via shell variable so Windows argv quoting cannot split it.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            result = self.install(
                root, "arm64", "--dry-run", inject="ORBIS_INSTALL_DIR='/tmp/a\nb'\n"
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("invalid install dir", result.stderr)

    def test_path_contains_dir_matches_glob_chars_literally(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            script = (ROOT / "install.sh").read_text(encoding="utf8")
            # Extract path_contains_dir function directly from install.sh.
            start = script.index("path_contains_dir()")
            end = script.index("\nmain()")
            fn = script[start:end]
            probe = (
                fn
                + '\nPATH="/tmp/ab:/usr/bin";'
                + ' if path_contains_dir "/tmp/a[b]"; then exit 2; fi'
                + '\nPATH="/tmp/a*b:/usr/bin";'
                + ' if path_contains_dir "/tmp/a*b"; then exit 0; else exit 3; fi'
            )
            check = subprocess.run([SH, "-c", probe], text=True, capture_output=True, timeout=30)
            self.assertEqual(check.returncode, 0, check.stderr)

    def test_base_url_rejects_control_chars_and_https_pins_curl_proto(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            result = self.install(
                root,
                "arm64",
                "--dry-run",
                "--version",
                "v1.2.3",
                inject="ORBIS_BASE_URL='https://example.com/rel\ninjected'\n",
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("control characters or newlines", result.stderr)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.release(root, "arm64")
            log_curl = r"""
curl() {
  printf '%s\n' "$*" >> curl.args
  case "$1" in
    -fsSLI) echo "https://github.com/example/repo/releases/tag/v1.2.3"; return 0;;
  esac
  while [ "$1" != -o ]; do shift; done
  cp "./${3##*/}" "$2"
}
"""
            result = self.install(root, "arm64", "--no-path", inject=log_curl)
            self.assertEqual(result.returncode, 0, result.stderr)
            logged = (root / "curl.args").read_text(encoding="utf-8")
            self.assertIn("--proto =https --proto-redir =https", logged)
