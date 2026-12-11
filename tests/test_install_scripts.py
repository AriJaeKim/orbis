"""Tests for Orbis cross-platform install scripts (install.ps1, install.sh, install.cmd)."""
from __future__ import annotations

import functools
import hashlib
import http.server
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
import zipfile


REPO_ROOT = Path(__file__).resolve().parent.parent
INSTALL_PS1 = REPO_ROOT / "install.ps1"
INSTALL_SH = REPO_ROOT / "install.sh"
INSTALL_CMD = REPO_ROOT / "install.cmd"

REQUIRED_WINDOWS_BINARIES = (
    "fleet-watch.exe",
    "fw-daemon.exe",
    "fw-hook-shim.exe",
    "fw-mcp.exe",
)
TEST_VERSION_TAG = "v0.1.0"
TEST_ARCHIVE_NAME = f"fleet-watch-{TEST_VERSION_TAG}-windows-x86_64.zip"
SUBPROCESS_TIMEOUT_SECONDS = 30


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format: str, *args: object) -> None:  # noqa: A002
        return


def _start_static_server(directory: Path) -> tuple[http.server.ThreadingHTTPServer, str]:
    handler = functools.partial(_QuietHandler, directory=str(directory))
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, f"http://127.0.0.1:{port}"


def _build_fixture_release(release_dir: Path, *, corrupt_checksum: bool = False) -> str:
    archive_path = release_dir / TEST_ARCHIVE_NAME
    inner_dir = f"fleet-watch-{TEST_VERSION_TAG}-windows-x86_64"
    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for name in REQUIRED_WINDOWS_BINARIES:
            zf.writestr(f"{inner_dir}/{name}", f"stub-{name}".encode("utf-8"))
        zf.writestr(f"{inner_dir}/LICENSE", b"MIT License\n")
        zf.writestr(f"{inner_dir}/NOTICE", b"Orbis Notice\n")

    digest = hashlib.sha256(archive_path.read_bytes()).hexdigest()
    recorded = ("0" * 64) if corrupt_checksum else digest
    (release_dir / "SHA256SUMS.txt").write_text(
        f"{recorded}  {TEST_ARCHIVE_NAME}\n",
        encoding="utf-8",
    )
    return digest


class TestInstallScriptsStatic(unittest.TestCase):
    def test_files_exist_and_not_stubs(self) -> None:
        for path in (INSTALL_PS1, INSTALL_SH, INSTALL_CMD):
            self.assertTrue(path.is_file(), f"missing {path}")
        self.assertIn("AriJaeKim/orbis", INSTALL_PS1.read_text(encoding="utf-8"))
        self.assertIn("AriJaeKim/orbis", INSTALL_SH.read_text(encoding="utf-8"))
        self.assertIn("install.ps1", INSTALL_CMD.read_text(encoding="utf-8"))

    def test_install_sh_uses_lf_line_endings(self) -> None:
        raw = INSTALL_SH.read_bytes()
        self.assertNotIn(b"\r", raw, "install.sh must use LF-only line endings")
        self.assertTrue(raw.startswith(b"#!/bin/sh\n"))

    def test_install_sh_syntax_if_shell_available(self) -> None:
        sh_bin = shutil.which("sh") or shutil.which("bash")
        if not sh_bin:
            self.skipTest("no POSIX sh/bash available")
        proc = subprocess.run(
            [sh_bin, "-n"],
            input=INSTALL_SH.read_bytes(),
            capture_output=True,
            timeout=SUBPROCESS_TIMEOUT_SECONDS,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr.decode("utf-8", errors="replace"))


@unittest.skipUnless(sys.platform == "win32", "PowerShell execution tests run on Windows")
class TestInstallPs1Windows(unittest.TestCase):
    def _run_ps(self, args: list[str]) -> subprocess.CompletedProcess[str]:
        ps_bin = shutil.which("powershell.exe") or shutil.which("pwsh")
        self.assertIsNotNone(ps_bin, "powershell.exe or pwsh required on Windows")
        return subprocess.run(
            [ps_bin, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(INSTALL_PS1), *args],
            capture_output=True,
            text=True,
            timeout=SUBPROCESS_TIMEOUT_SECONDS,
            check=False,
        )

    def test_powershell_ast_parses_cleanly(self) -> None:
        ps_bin = shutil.which("powershell.exe") or shutil.which("pwsh")
        self.assertIsNotNone(ps_bin)
        check_cmd = (
            "$errors = $null; "
            f"[void][System.Management.Automation.Language.Parser]::ParseFile('{INSTALL_PS1}', [ref]$null, [ref]$errors); "
            "if ($errors -and $errors.Count -gt 0) { $errors | ForEach-Object { Write-Error $_.Message }; exit 1 }"
        )
        proc = subprocess.run(
            [ps_bin, "-NoProfile", "-Command", check_cmd],
            capture_output=True,
            text=True,
            timeout=SUBPROCESS_TIMEOUT_SECONDS,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_dry_run_writes_nothing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "target-bin"
            proc = self._run_ps(["-Version", TEST_VERSION_TAG, "-InstallDir", str(dest), "-DryRun"])
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            self.assertIn(TEST_ARCHIVE_NAME, proc.stdout)
            self.assertFalse(dest.exists(), "DryRun must not create InstallDir")

    def test_local_http_install_verifies_sha256_and_extracts(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            release_dir = tmp_path / "release"
            release_dir.mkdir()
            install_dir = tmp_path / "installed"
            digest = _build_fixture_release(release_dir, corrupt_checksum=False)

            server, base_url = _start_static_server(release_dir)
            try:
                proc = self._run_ps([
                    "-Version", TEST_VERSION_TAG,
                    "-InstallDir", str(install_dir),
                    "-BaseUrl", base_url,
                    "-NoPath",
                ])
            finally:
                server.shutdown()
                server.server_close()

            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            self.assertIn(f"SHA-256 verified: {digest}", proc.stdout)
            for name in REQUIRED_WINDOWS_BINARIES:
                target = install_dir / name
                self.assertTrue(target.is_file(), f"missing installed binary {name}")
                self.assertEqual(target.read_text(encoding="utf-8"), f"stub-{name}")
            self.assertTrue((install_dir / "LICENSE").is_file())
            self.assertTrue((install_dir / "NOTICE").is_file())

    def test_local_http_install_fails_closed_on_checksum_mismatch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            release_dir = tmp_path / "release"
            release_dir.mkdir()
            install_dir = tmp_path / "installed"
            _build_fixture_release(release_dir, corrupt_checksum=True)

            server, base_url = _start_static_server(release_dir)
            try:
                proc = self._run_ps([
                    "-Version", TEST_VERSION_TAG,
                    "-InstallDir", str(install_dir),
                    "-BaseUrl", base_url,
                    "-NoPath",
                ])
            finally:
                server.shutdown()
                server.server_close()

            self.assertNotEqual(proc.returncode, 0, "mismatched SHA-256 must fail closed")
            self.assertIn("SHA-256 mismatch", proc.stderr + proc.stdout)
            self.assertFalse(install_dir.exists(), "failed checksum must not populate InstallDir")

    def test_iex_dry_run_preserves_caller_scope_and_does_not_exit_session(self) -> None:
        ps_bin = shutil.which("powershell.exe") or shutil.which("pwsh")
        self.assertIsNotNone(ps_bin)
        cmd = (
            "$env:ORBIS_VERSION='v0.1.0'; $env:ORBIS_DRY_RUN='1'; "
            f"$script = Get-Content -Raw '{INSTALL_PS1}'; "
            "Invoke-Expression $script; "
            "Write-Output ('AFTER_IEX_OK:' + $ErrorActionPreference)"
        )
        proc = subprocess.run(
            [ps_bin, "-NoProfile", "-Command", cmd],
            capture_output=True,
            text=True,
            timeout=SUBPROCESS_TIMEOUT_SECONDS,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertIn("AFTER_IEX_OK:Continue", proc.stdout)

    def test_install_cmd_propagates_nonzero_exit_code(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            shutil.copyfile(INSTALL_CMD, tmp_path / "install.cmd")
            (tmp_path / "install.ps1").write_text("exit 7\n", encoding="utf-8")
            proc = subprocess.run(
                ["cmd.exe", "/c", str(tmp_path / "install.cmd")],
                capture_output=True,
                text=True,
                timeout=SUBPROCESS_TIMEOUT_SECONDS,
                check=False,
            )
            self.assertEqual(proc.returncode, 7, proc.stderr + proc.stdout)

    def test_path_helper_handles_single_entry_and_missing_session_under_strict_mode(self) -> None:
        ps_bin = shutil.which("powershell.exe") or shutil.which("pwsh")
        self.assertIsNotNone(ps_bin)
        cmd = (
            "Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop'; "
            "$currentUserPath = 'C:\\only'; $TargetDir = 'C:\\newbin'; "
            "$entries = @($currentUserPath -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }); "
            "$newUserPath = if ($entries.Count -gt 0) { ($entries + $TargetDir) -join ';' } else { $TargetDir }; "
            "$sessionMatches = @('C:\\Windows' -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) -and $_.TrimEnd('\\').ToLowerInvariant() -eq $TargetDir.ToLowerInvariant() }); "
            "Write-Output ($newUserPath + '|' + $sessionMatches.Count)"
        )
        proc = subprocess.run(
            [ps_bin, "-NoProfile", "-Command", cmd],
            capture_output=True,
            text=True,
            timeout=SUBPROCESS_TIMEOUT_SECONDS,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertIn("C:\\only;C:\\newbin|0", proc.stdout)


if __name__ == "__main__":
    unittest.main()
