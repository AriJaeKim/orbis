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


@functools.lru_cache(maxsize=4)
def _build_version_exe(
    output_line: str = "Fleet Watch 0.1.0 (fleet-watch, rust, windows/x86_64)",
    exit_code: int = 0,
) -> bytes:
    ps_bin = shutil.which("powershell.exe") or shutil.which("pwsh")
    assert ps_bin is not None, "powershell.exe or pwsh required on Windows"
    with tempfile.TemporaryDirectory() as tmp:
        out_exe = Path(tmp) / "fleet-watch.exe"
        escaped = output_line.replace("\\", "\\\\").replace('"', '\\"')
        cs = (
            "public static class Program { public static int Main() { "
            f'System.Console.WriteLine("{escaped}"); return {exit_code}; '
            "} }"
        )
        cmd = (
            f"Add-Type -OutputType ConsoleApplication -OutputAssembly '{out_exe}' "
            f"-TypeDefinition '{cs}'"
        )
        proc = subprocess.run(
            [ps_bin, "-NoProfile", "-Command", cmd],
            capture_output=True,
            text=True,
            timeout=SUBPROCESS_TIMEOUT_SECONDS,
            check=False,
        )
        assert proc.returncode == 0, proc.stderr + proc.stdout
        return out_exe.read_bytes()


def _build_fixture_release(release_dir: Path, *, corrupt_checksum: bool = False,
                           omit: str = "", cli: bytes | None = None) -> str:
    archive_path = release_dir / TEST_ARCHIVE_NAME
    inner_dir = f"fleet-watch-{TEST_VERSION_TAG}-windows-x86_64"
    with zipfile.ZipFile(archive_path, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for name in REQUIRED_WINDOWS_BINARIES:
            if name != omit:
                data = cli if name == "fleet-watch.exe" and cli is not None else f"stub-{name}".encode()
                zf.writestr(f"{inner_dir}/{name}", data)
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
    def _run_ps(self, args: list[str], script: Path = INSTALL_PS1) -> subprocess.CompletedProcess[str]:
        ps_bin = shutil.which("powershell.exe") or shutil.which("pwsh")
        self.assertIsNotNone(ps_bin, "powershell.exe or pwsh required on Windows")
        env = {k: v for k, v in os.environ.items() if not k.startswith("ORBIS_")}
        env["PATH"] = sys.base_prefix + os.pathsep + env["PATH"]  # DLLs for the --version fixture
        return subprocess.run(
            [ps_bin, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(script), *args],
            env=env,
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
            cli = _build_version_exe()
            digest = _build_fixture_release(release_dir, corrupt_checksum=False, cli=cli)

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
                expected = cli if name == "fleet-watch.exe" else f"stub-{name}".encode()
                self.assertEqual(target.read_bytes(), expected)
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

    def _upgrade(self, dest: Path, *, omit: str = "", fail_copy: bool = False, cli: bytes | None = None):
        release = dest.parent / "release"
        release.mkdir()
        _build_fixture_release(release, omit=omit, cli=cli)
        server, url = _start_static_server(release)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        args = ["-Version", TEST_VERSION_TAG, "-InstallDir", str(dest), "-BaseUrl", url, "-NoPath"]
        if not fail_copy:
            return self._run_ps(args)

        # Shadow only Copy-Item, leaving extraction, renames and rollback on the real filesystem.
        wrapper = dest.parent / "fail-copy.ps1"
        wrapper.write_text(r"""
param($Installer, $Version, $InstallDir, $BaseUrl, [switch]$NoPath)
function Copy-Item {
    param([Alias('Path')]$LiteralPath, $Destination, [switch]$Force)
    if ($Destination -eq (Join-Path $InstallDir 'fw-daemon.exe')) {
        [IO.File]::WriteAllText($Destination, 'partial')
        throw 'simulated copy failure'
    }
    Microsoft.PowerShell.Management\Copy-Item @PSBoundParameters
}
& $Installer -Version $Version -InstallDir $InstallDir -BaseUrl $BaseUrl -NoPath
""", encoding="utf-8")
        return self._run_ps([str(INSTALL_PS1), *args], wrapper)

    def _installed(self, name: str = "bin") -> Path:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        dest = Path(tmp.name) / name
        dest.mkdir()
        for binary in REQUIRED_WINDOWS_BINARIES:
            (dest / binary).write_bytes(f"original-{binary}".encode())
        return dest

    def test_incomplete_archive_leaves_all_originals_in_place(self) -> None:
        dest = self._installed()
        # A copy attempted before checking the last entry would fail for a different reason.
        proc = self._upgrade(dest, omit=REQUIRED_WINDOWS_BINARIES[-1], fail_copy=True)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("missing required binary", proc.stderr)
        for name in REQUIRED_WINDOWS_BINARIES:
            self.assertEqual((dest / name).read_bytes(), f"original-{name}".encode())

    def test_failed_second_copy_restores_current_and_earlier_binaries(self) -> None:
        dest = self._installed("Tools[1]")
        neighbor = dest.with_name("Tools1")
        neighbor.mkdir()
        stale_backup = neighbor / "fw-daemon.exe.old"
        stale_backup.write_bytes(b"unrelated")
        proc = self._upgrade(dest, fail_copy=True)
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("simulated copy failure", proc.stderr)
        self.assertEqual(stale_backup.read_bytes(), b"unrelated")
        self.assertEqual({p.name: p.read_bytes() for p in dest.iterdir()},
                         {name: f"original-{name}".encode() for name in REQUIRED_WINDOWS_BINARIES})

    def test_failed_fresh_copy_removes_new_and_partial_binaries(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "new"
            proc = self._upgrade(dest, fail_copy=True)
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("simulated copy failure", proc.stderr)
            self.assertEqual(list(dest.iterdir()), [])

    def test_upgrade_treats_brackets_as_literal(self) -> None:
        dest = self._installed("Tools[1]")
        neighbor = dest.with_name("Tools1")
        neighbor.mkdir()
        for name in REQUIRED_WINDOWS_BINARIES:
            (neighbor / name).write_bytes(b"untouched")
        # Use a real --version command so wildcard expansion by & is observable.
        cli = _build_version_exe()
        proc = self._upgrade(dest, cli=cli)
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertIn("Fleet Watch 0.1.0 (fleet-watch, rust, windows/x86_64)", proc.stdout)
        for name in REQUIRED_WINDOWS_BINARIES:
            expected = cli if name == "fleet-watch.exe" else f"stub-{name}".encode()
            self.assertEqual((dest / name).read_bytes(), expected)
            self.assertEqual((neighbor / name).read_bytes(), b"untouched")
        self.assertFalse(list(dest.glob("*.old")))

    def test_broken_version_binary_rolls_back_before_deleting_backups(self) -> None:
        for label, bad_cli in (
            ("invalid_output", _build_version_exe("unexpected banner")),
            ("nonzero_exit", _build_version_exe("Fleet Watch 0.1.0 (fleet-watch, rust, windows/x86_64)", exit_code=2)),
        ):
            with self.subTest(case=label):
                dest = self._installed()
                proc = self._upgrade(dest, cli=bad_cli)
                self.assertNotEqual(proc.returncode, 0, proc.stdout + proc.stderr)
                self.assertEqual(
                    {p.name: p.read_bytes() for p in dest.iterdir()},
                    {name: f"original-{name}".encode() for name in REQUIRED_WINDOWS_BINARIES},
                )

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

    def _extract_path_functions(self) -> str:
        text = INSTALL_PS1.read_text(encoding="utf-8")
        start = text.index("$MAX_CMD_PATH_LENGTH = ")
        end = text.index("# Resolve effective options")
        return text[start:end]

    def test_add_dir_to_user_path_preserves_reg_expand_sz_and_dedups_variants(self) -> None:
        ps_bin = shutil.which("powershell.exe") or shutil.which("pwsh")
        self.assertIsNotNone(ps_bin)
        funcs = self._extract_path_functions()
        cmd = (
            "Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop';\n"
            + funcs
            + "\n"
            + r"""
$subKey = 'Software\OrbisTest-' + [Guid]::NewGuid().ToString('N')
$key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($subKey)
try {
    $seed = '%USERPROFILE%\.local\bin;"C:\Foo\Bin";C:\'
    $key.SetValue('Path', $seed, [Microsoft.Win32.RegistryValueKind]::ExpandString)
    $key.Dispose()

    # Slash, trailing-slash, quote, '..' and drive-root variants must not duplicate.
    foreach ($variant in @('C:/foo/bin', 'C:\Foo\Bin\', 'C:\Foo\bar\..\Bin', 'C:\', 'C:/')) {
        if (Add-DirToUserPath -TargetDir $variant -RegistrySubKey $subKey -SkipSessionUpdate) {
            throw "unexpected duplicate addition for $variant"
        }
    }
    # Adding a brand-new dir succeeds and preserves REG_EXPAND_SZ + literal %USERPROFILE%.
    if (-not (Add-DirToUserPath -TargetDir 'C:\NewOrbis\bin' -RegistrySubKey $subKey -SkipSessionUpdate)) {
        throw 'expected new directory to be added'
    }
    $check = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($subKey, $false)
    $kind = $check.GetValueKind('Path')
    $raw = $check.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $check.Dispose()
    if ($kind -ne [Microsoft.Win32.RegistryValueKind]::ExpandString) { throw "kind changed to $kind" }
    if ($raw -notlike '*%USERPROFILE%\.local\bin*') { throw "env var expanded: $raw" }
    if ($raw -notlike '*C:\NewOrbis\bin*') { throw "new dir missing: $raw" }
    Write-Output 'EXPAND_SZ_OK'
} finally {
    [Microsoft.Win32.Registry]::CurrentUser.DeleteSubKeyTree($subKey, $false)
}
"""
        )
        proc = subprocess.run(
            [ps_bin, "-NoProfile", "-Command", cmd],
            capture_output=True,
            text=True,
            timeout=SUBPROCESS_TIMEOUT_SECONDS,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertIn("EXPAND_SZ_OK", proc.stdout)

    def test_add_dir_to_user_path_expands_for_dedup_and_tolerates_malformed_entries(self) -> None:
        ps_bin = shutil.which("powershell.exe") or shutil.which("pwsh")
        self.assertIsNotNone(ps_bin)
        funcs = self._extract_path_functions()
        self.assertIn("SendMessageTimeout", funcs)
        self.assertIn("WM_SETTINGCHANGE", funcs)
        self.assertIn('"Environment"', funcs)
        self.assertIn("Publish-EnvironmentChange", funcs)
        cmd = (
            "Set-StrictMode -Version Latest; $ErrorActionPreference = 'Stop';\n"
            + funcs
            + "\n"
            + r"""
$subKey = 'Software\OrbisTest-' + [Guid]::NewGuid().ToString('N')
$key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($subKey)
try {
    $seed = '%USERPROFILE%\.local\bin;C:\a|b;"C:\Foo\Bin";C:\'
    $key.SetValue('Path', $seed, [Microsoft.Win32.RegistryValueKind]::ExpandString)
    $key.Dispose()

    $expanded = Join-Path $env:USERPROFILE '.local\bin'
    if (Add-DirToUserPath -TargetDir $expanded -RegistrySubKey $subKey -SkipSessionUpdate) {
        throw "expanded path duplicated raw %USERPROFILE% entry: $expanded"
    }
    if (Add-DirToUserPath -TargetDir '%USERPROFILE%/.local/bin/' -RegistrySubKey $subKey -SkipSessionUpdate) {
        throw 'raw %USERPROFILE% variant duplicated'
    }
    if (-not (Add-DirToUserPath -TargetDir 'C:\NewOrbis\bin' -RegistrySubKey $subKey -SkipSessionUpdate)) {
        throw 'malformed PATH entry aborted valid append'
    }
    $check = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($subKey, $false)
    $kind = $check.GetValueKind('Path')
    $raw = $check.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    $check.Dispose()
    if ($kind -ne [Microsoft.Win32.RegistryValueKind]::ExpandString) { throw "kind changed to $kind" }
    if ($raw -notlike '*%USERPROFILE%\.local\bin*') { throw "raw env var lost: $raw" }
    if ($raw -notlike '*C:\a|b*') { throw "malformed entry lost: $raw" }
    if ($raw -notlike '*C:\NewOrbis\bin*') { throw "new dir missing: $raw" }
    Write-Output 'DEDUP_AND_MALFORMED_OK'
} finally {
    [Microsoft.Win32.Registry]::CurrentUser.DeleteSubKeyTree($subKey, $false)
}
"""
        )
        proc = subprocess.run(
            [ps_bin, "-NoProfile", "-Command", cmd],
            capture_output=True,
            text=True,
            timeout=SUBPROCESS_TIMEOUT_SECONDS,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertIn("DEDUP_AND_MALFORMED_OK", proc.stdout)

    def test_semicolon_and_unset_userprofile_fail_closed(self) -> None:
        ps_bin = shutil.which("powershell.exe") or shutil.which("pwsh")
        self.assertIsNotNone(ps_bin)
        with tempfile.TemporaryDirectory() as tmp:
            proc = self._run_ps(["-Version", TEST_VERSION_TAG, "-InstallDir", f"{tmp};C:\\bad", "-DryRun"])
            self.assertNotEqual(proc.returncode, 0)
            self.assertIn("';'", proc.stderr + proc.stdout)

        env = {k: v for k, v in os.environ.items() if not k.startswith("ORBIS_") and k.upper() != "USERPROFILE"}
        proc = subprocess.run(
            [ps_bin, "-NoProfile", "-ExecutionPolicy", "Bypass", "-File", str(INSTALL_PS1), "-Version", TEST_VERSION_TAG, "-DryRun"],
            env=env,
            capture_output=True,
            text=True,
            timeout=SUBPROCESS_TIMEOUT_SECONDS,
            check=False,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("USERPROFILE", proc.stderr + proc.stdout)


if __name__ == "__main__":
    unittest.main()
