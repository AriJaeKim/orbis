<#
.SYNOPSIS
    Install Orbis native binaries on Windows from GitHub Releases with SHA-256 verification.
.DESCRIPTION
    Downloads the matching Orbis Windows x86_64 release archive from GitHub Releases,
    verifies its SHA-256 checksum against SHA256SUMS.txt (fail-closed), extracts the
    native binaries into a user-controlled directory, and optionally adds that directory
    to the User PATH or installs the background service when explicitly requested.

    One-liner:
      irm https://raw.githubusercontent.com/AriJaeKim/orbis/main/install.ps1 | iex

    Environment variable overrides (for piped execution):
      ORBIS_VERSION          Release tag (e.g. v0.1.0) or "latest"
      ORBIS_INSTALL_DIR      Destination directory (default: $env:USERPROFILE\.fleet-watch\bin)
      ORBIS_REPO             GitHub owner/repo (default: AriJaeKim/orbis)
      ORBIS_BASE_URL         Optional download base URL override (still SHA-256 verified)
      ORBIS_DRY_RUN          Set to 1/true to resolve and print without modifying disk
      ORBIS_INSTALL_SERVICE  Set to 1/true to run fw-daemon --install-service after install
      ORBIS_NO_PATH          Set to 1/true to skip adding InstallDir to User PATH
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [string]$InstallDir = "",
    [string]$Repo = "",
    [string]$BaseUrl = "",
    [switch]$DryRun,
    [switch]$InstallService,
    [switch]$NoPath
)

& {
param(
    [string]$Version,
    [string]$InstallDir,
    [string]$Repo,
    [string]$BaseUrl,
    [bool]$DryRun,
    [bool]$InstallService,
    [bool]$NoPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Named constants (no magic numbers)
$DEFAULT_REPO = "AriJaeKim/orbis"
$DEFAULT_VERSION = "latest"
$DEFAULT_SUBDIR_PARENT = ".fleet-watch"
$DEFAULT_SUBDIR_BIN = "bin"
$ASSET_PREFIX = "fleet-watch"
$ASSET_PLATFORM_WIN_X64 = "windows-x86_64"
$ASSET_EXTENSION_ZIP = ".zip"
$CHECKSUMS_FILENAME = "SHA256SUMS.txt"
$HTTP_TIMEOUT_SECONDS = 60
$SHA256_HEX_LENGTH = 64
$MIN_BINARY_BYTES = 1
$MAX_CMD_PATH_LENGTH = 2047
$MAX_REG_PATH_LENGTH = 32767
$REPO_PATTERN = '^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$'
$VERSION_PATTERN = '^v[0-9]+\.[0-9]+\.[0-9]+([-.][A-Za-z0-9.]+)?$'
$SHA256_PATTERN = '^[0-9a-fA-F]{64}$'
$REQUIRED_BINARIES = @("fleet-watch.exe", "fw-daemon.exe", "fw-hook-shim.exe", "fw-mcp.exe")
$OPTIONAL_DOCS = @("LICENSE", "NOTICE")

function Test-EnvTruthy {
    param([string]$Value)
    if ([string]::IsNullOrWhiteSpace($Value)) { return $false }
    return @("1", "true", "yes", "on") -contains $Value.Trim().ToLowerInvariant()
}

function Enable-Tls12 {
    try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch {}
}

function Get-HostArch {
    $arch = if ([string]::IsNullOrWhiteSpace($env:PROCESSOR_ARCHITEW6432)) { $env:PROCESSOR_ARCHITECTURE } else { $env:PROCESSOR_ARCHITEW6432 }
    if ([string]::IsNullOrWhiteSpace($arch)) { return "unknown" }
    return $arch.Trim().ToUpperInvariant()
}

function Resolve-ReleaseTag {
    param(
        [string]$RequestedVersion,
        [string]$TargetRepo
    )
    if ($RequestedVersion -ne $DEFAULT_VERSION) {
        $normalized = $RequestedVersion.Trim()
        if ($normalized -notmatch '^v') {
            $normalized = "v$normalized"
        }
        if ($normalized -notmatch $VERSION_PATTERN) {
            throw "Invalid version '$RequestedVersion'. Expected format like v0.1.0."
        }
        return $normalized
    }

    $latestUrl = "https://github.com/$TargetRepo/releases/latest"
    $resolvedTag = $null

    try {
        $req = [System.Net.HttpWebRequest]::Create($latestUrl)
        $req.Method = "HEAD"
        $req.AllowAutoRedirect = $true
        $req.Timeout = $HTTP_TIMEOUT_SECONDS * 1000
        $req.UserAgent = "orbis-installer"
        $resp = $req.GetResponse()
        try {
            $finalUri = $resp.ResponseUri.AbsoluteUri
            if ($finalUri -match '/releases/tag/([^/?#]+)$') {
                $resolvedTag = $Matches[1]
            }
        } finally {
            $resp.Close()
        }
    } catch {
        # Fallback to GitHub Releases API below
    }

    if ([string]::IsNullOrWhiteSpace($resolvedTag)) {
        $apiUrl = "https://api.github.com/repos/$TargetRepo/releases/latest"
        $headers = @{ "User-Agent" = "orbis-installer"; "Accept" = "application/vnd.github+json" }
        $release = Invoke-RestMethod -Uri $apiUrl -Headers $headers -TimeoutSec $HTTP_TIMEOUT_SECONDS
        if ($null -ne $release -and -not [string]::IsNullOrWhiteSpace($release.tag_name)) {
            $resolvedTag = [string]$release.tag_name
        }
    }

    if ([string]::IsNullOrWhiteSpace($resolvedTag) -or ($resolvedTag -notmatch $VERSION_PATTERN)) {
        throw "Failed to resolve latest release tag for $TargetRepo."
    }
    return $resolvedTag
}

function Parse-ExpectedSha256 {
    param(
        [string]$Text,
        [string]$AssetName,
        [bool]$AllowBare = $false
    )
    foreach ($rawLine in ($Text -split "`r?`n")) {
        $line = $rawLine.Trim()
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        # Format 1: "<64-hex>  <filename>" or "<64-hex> *<filename>"
        if ($line -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
            $hash = $Matches[1].ToLowerInvariant()
            $name = $Matches[2].Trim()
            if ($name -eq $AssetName -or ($name -eq "./$AssetName")) {
                return $hash
            }
        }
        # Format 2: bare "<64-hex>" (single-file .sha256 sidecar only)
        if ($AllowBare -and ($line -match $SHA256_PATTERN)) {
            return $line.ToLowerInvariant()
        }
    }
    return $null
}

function Invoke-DownloadFile {
    param(
        [string]$Uri,
        [string]$OutFile
    )
    $params = @{
        Uri             = $Uri
        OutFile         = $OutFile
        TimeoutSec      = $HTTP_TIMEOUT_SECONDS
        UseBasicParsing = $true
        Headers         = @{ "User-Agent" = "orbis-installer" }
    }
    Invoke-WebRequest @params | Out-Null
}

function Assert-SafePathEntry {
    param([string]$PathValue)
    if ([string]::IsNullOrWhiteSpace($PathValue)) { throw "InstallDir cannot be empty or whitespace." }
    if ($PathValue.Contains(';')) { throw "InstallDir '$PathValue' must not contain ';'." }
    if ($PathValue -match '[\x00-\x1F\x7F]') { throw "InstallDir must not contain control characters." }
}

function Normalize-PathEntry {
    param([string]$Entry)
    $value = $Entry.Trim()
    if ($value.Length -ge 2 -and $value.StartsWith('"') -and $value.EndsWith('"')) { $value = $value.Substring(1, $value.Length - 2).Trim() }
    if ([string]::IsNullOrWhiteSpace($value)) { return "" }
    try { $value = [Environment]::ExpandEnvironmentVariables($value) } catch {}
    $value = $value.Replace('/', '\')
    try {
        if ([System.IO.Path]::IsPathRooted($value) -and -not $value.Contains('%')) { $value = [System.IO.Path]::GetFullPath($value) }
        $root = [System.IO.Path]::GetPathRoot($value)
        if (-not [string]::IsNullOrEmpty($root) -and $value.TrimEnd('\') -eq $root.TrimEnd('\')) { return ($root.TrimEnd('\') + '\').ToLowerInvariant() }
    } catch {
        # Keep trimmed slash-normalized string when path syntax is invalid (e.g. C:\a|b)
    }
    return $value.TrimEnd('\').ToLowerInvariant()
}

function Publish-EnvironmentChange {
    $HWND_BROADCAST = [IntPtr]0xffff; $WM_SETTINGCHANGE = [uint32]0x001A
    $SMTO_ABORTIFHUNG = [uint32]0x0002; $ENV_BROADCAST_TIMEOUT_MS = [uint32]5000
    try {
        if (-not ([System.Management.Automation.PSTypeName]'Orbis.NativeEnvBroadcast').Type) {
            Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
namespace Orbis { public static class NativeEnvBroadcast {
    [DllImport("user32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    public static extern IntPtr SendMessageTimeout(IntPtr hWnd, uint Msg, UIntPtr wParam, string lParam, uint fuFlags, uint uTimeout, out UIntPtr lpdwResult);
} }
'@
        }
        $result = [UIntPtr]::Zero
        $sent = [Orbis.NativeEnvBroadcast]::SendMessageTimeout($HWND_BROADCAST, $WM_SETTINGCHANGE, [UIntPtr]::Zero, "Environment", $SMTO_ABORTIFHUNG, $ENV_BROADCAST_TIMEOUT_MS, [ref]$result)
        if ($sent -eq [IntPtr]::Zero) { Write-Warning "Broadcast of WM_SETTINGCHANGE (Environment) did not complete; open a new terminal to pick up PATH changes." }
    } catch { Write-Warning "Failed to broadcast WM_SETTINGCHANGE (Environment): $_" }
}

function Add-DirToUserPath {
    param(
        [string]$TargetDir,
        [string]$RegistrySubKey = "Environment",
        [switch]$SkipSessionUpdate
    )
    Assert-SafePathEntry -PathValue $TargetDir
    $normalizedTarget = Normalize-PathEntry -Entry $TargetDir

    $key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey($RegistrySubKey)
    if ($null -eq $key) {
        throw "Failed to open HKCU\$RegistrySubKey for PATH update."
    }
    try {
        $rawValue = $key.GetValue("Path", $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $valueKind = if ($null -ne $rawValue) {
            $key.GetValueKind("Path")
        } else {
            [Microsoft.Win32.RegistryValueKind]::ExpandString
        }
        $currentUserPath = if ($null -ne $rawValue) { [string]$rawValue } else { "" }
        $entries = @()
        if (-not [string]::IsNullOrWhiteSpace($currentUserPath)) {
            $entries = @($currentUserPath -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
        }
        foreach ($entry in $entries) {
            if ((Normalize-PathEntry -Entry $entry) -eq $normalizedTarget) {
                return $false
            }
        }
        $newUserPath = if ($entries.Count -gt 0) { ($entries + $TargetDir) -join ';' } else { $TargetDir }
        if ($newUserPath.Length -gt $MAX_REG_PATH_LENGTH) {
            throw "Updated User PATH exceeds $MAX_REG_PATH_LENGTH characters."
        }
        if ($newUserPath.Length -gt $MAX_CMD_PATH_LENGTH) {
            Write-Warning "User PATH length ($($newUserPath.Length)) exceeds legacy cmd.exe limit of $MAX_CMD_PATH_LENGTH characters."
        }
        $key.SetValue("Path", $newUserPath, $valueKind)
    } finally {
        $key.Dispose()
    }

    if ($RegistrySubKey -eq "Environment") {
        Publish-EnvironmentChange
    }

    if (-not $SkipSessionUpdate) {
        $sessionMatches = @(
            $env:Path -split ';' |
                Where-Object { -not [string]::IsNullOrWhiteSpace($_) -and (Normalize-PathEntry -Entry $_) -eq $normalizedTarget }
        )
        if ($sessionMatches.Count -eq 0) {
            $env:Path = "$TargetDir;$env:Path"
        }
    }
    return $true
}

# Resolve effective options from parameters + environment overrides
Enable-Tls12

if ([string]::IsNullOrWhiteSpace($Repo)) {
    $Repo = if (-not [string]::IsNullOrWhiteSpace($env:ORBIS_REPO)) { $env:ORBIS_REPO } else { $DEFAULT_REPO }
}
$Repo = $Repo.Trim()
if ($Repo -notmatch $REPO_PATTERN) {
    throw "Invalid repository '$Repo'. Expected format: owner/repo."
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    $Version = if (-not [string]::IsNullOrWhiteSpace($env:ORBIS_VERSION)) { $env:ORBIS_VERSION } else { $DEFAULT_VERSION }
}

if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    if (-not [string]::IsNullOrWhiteSpace($env:ORBIS_INSTALL_DIR)) {
        $InstallDir = $env:ORBIS_INSTALL_DIR
    } elseif (-not [string]::IsNullOrWhiteSpace($env:USERPROFILE)) {
        $InstallDir = Join-Path (Join-Path $env:USERPROFILE $DEFAULT_SUBDIR_PARENT) $DEFAULT_SUBDIR_BIN
    } else {
        throw "USERPROFILE is not set or empty. Pass -InstallDir or set ORBIS_INSTALL_DIR."
    }
}
Assert-SafePathEntry -PathValue $InstallDir

if ([string]::IsNullOrWhiteSpace($BaseUrl) -and -not [string]::IsNullOrWhiteSpace($env:ORBIS_BASE_URL)) {
    $BaseUrl = $env:ORBIS_BASE_URL
}

if (-not $DryRun -and (Test-EnvTruthy $env:ORBIS_DRY_RUN)) { $DryRun = $true }
if (-not $InstallService -and (Test-EnvTruthy $env:ORBIS_INSTALL_SERVICE)) { $InstallService = $true }
if (-not $NoPath -and (Test-EnvTruthy $env:ORBIS_NO_PATH)) { $NoPath = $true }

$hostArch = Get-HostArch
if ($hostArch -ne "AMD64" -and $hostArch -ne "X64") {
    throw "Unsupported Windows architecture '$hostArch'. Prebuilt Windows binaries currently target x86_64 (AMD64). Build from source using docs/SETUP.md."
}

$tag = Resolve-ReleaseTag -RequestedVersion $Version -TargetRepo $Repo
$assetName = "$ASSET_PREFIX-$tag-$ASSET_PLATFORM_WIN_X64$ASSET_EXTENSION_ZIP"

$downloadBase = if (-not [string]::IsNullOrWhiteSpace($BaseUrl)) {
    $trimmedBase = $BaseUrl.Trim().TrimEnd('/')
    if ($trimmedBase -notmatch '^(https://|http://(127\.0\.0\.1|localhost|\[::1\])(:\d+)?(/|$))') {
        throw "Invalid BaseUrl '$BaseUrl'. Must use https:// (or http:// on loopback only)."
    }
    $trimmedBase
} else {
    "https://github.com/$Repo/releases/download/$tag"
}

$assetUrl = "$downloadBase/$assetName"
$checksumsUrl = "$downloadBase/$CHECKSUMS_FILENAME"
$sidecarUrl = "$downloadBase/$assetName.sha256"

Write-Host "Orbis installer (Windows $hostArch)"
Write-Host "  Repository : $Repo"
Write-Host "  Release    : $tag"
Write-Host "  Asset      : $assetName"
Write-Host "  Download   : $assetUrl"
Write-Host "  InstallDir : $InstallDir"

if ($DryRun) {
    Write-Host "Dry run complete; no files were downloaded or modified."
    return
}

$tempRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("orbis-install-" + [Guid]::NewGuid().ToString("N"))
[void][IO.Directory]::CreateDirectory($tempRoot)

try {
    $archivePath = Join-Path $tempRoot $assetName
    $checksumPath = Join-Path $tempRoot $CHECKSUMS_FILENAME
    $extractDir = Join-Path $tempRoot "extract"

    Write-Host "Downloading $assetName..."
    Invoke-DownloadFile -Uri $assetUrl -OutFile $archivePath

    Write-Host "Fetching SHA-256 checksums..."
    $expectedHash = $null
    try {
        Invoke-DownloadFile -Uri $checksumsUrl -OutFile $checksumPath
        $expectedHash = Parse-ExpectedSha256 -Text (Get-Content -LiteralPath $checksumPath -Raw) -AssetName $assetName
    } catch {
        # Fallback to per-asset .sha256 sidecar
    }

    if ([string]::IsNullOrWhiteSpace($expectedHash)) {
        $sidecarPath = Join-Path $tempRoot "$assetName.sha256"
        Invoke-DownloadFile -Uri $sidecarUrl -OutFile $sidecarPath
        $expectedHash = Parse-ExpectedSha256 -Text (Get-Content -LiteralPath $sidecarPath -Raw) -AssetName $assetName -AllowBare $true
    }

    if ([string]::IsNullOrWhiteSpace($expectedHash) -or $expectedHash.Length -ne $SHA256_HEX_LENGTH) {
        throw "Checksum verification failed: could not locate a valid SHA-256 hash for $assetName."
    }

    $actualHash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualHash -ne $expectedHash) {
        throw "SHA-256 mismatch for $assetName! Expected $expectedHash, got $actualHash. Aborting install."
    }
    Write-Host "SHA-256 verified: $actualHash"

    Expand-Archive -LiteralPath $archivePath -DestinationPath $extractDir -Force

    # Check the whole release before touching the installation.
    $files = [ordered]@{}
    foreach ($name in ($REQUIRED_BINARIES + $OPTIONAL_DOCS)) {
        $found = Get-ChildItem -LiteralPath $extractDir -Filter $name -Recurse -File | Select-Object -First 1
        if ($name -in $REQUIRED_BINARIES -and ($null -eq $found -or $found.Length -lt $MIN_BINARY_BYTES)) {
            throw "Release archive is missing required binary '$name'."
        }
        if ($null -ne $found) { $files[$name] = $found.FullName }
    }

    # New-Item has no -LiteralPath on Windows PowerShell 5.1.
    $InstallDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($InstallDir)
    [void][IO.Directory]::CreateDirectory($InstallDir)
    # PowerShell's call operator also expands brackets in executable paths.
    $cliPath = [WildcardPattern]::Escape((Join-Path $InstallDir "fleet-watch.exe"))
    $daemonPath = [WildcardPattern]::Escape((Join-Path $InstallDir "fw-daemon.exe"))
    $cliVersion = $null
    $changes = [Collections.Stack]::new()
    $upgradeId = [Guid]::NewGuid().ToString("N")
    $destPath = $InstallDir
    try {
        foreach ($name in $files.Keys) {
            $destPath = Join-Path $InstallDir $name
            $backupPath = $null
            if (Test-Path -LiteralPath $destPath) {
                if (-not (Test-Path -LiteralPath $destPath -PathType Leaf)) {
                    throw "Expected a file at '$destPath'."
                }
                $backupPath = "$destPath.$upgradeId.old"
                Move-Item -LiteralPath $destPath -Destination $backupPath
            }
            # Register before the copy, which may leave a partial file behind.
            $changes.Push(@{ Path = $destPath; Backup = $backupPath })
            Copy-Item -LiteralPath $files[$name] -Destination $destPath -Force
        }
        $destPath = Join-Path $InstallDir "fleet-watch.exe"
        $versionLines = @(& $cliPath --version 2>&1)
        if ($LASTEXITCODE -ne 0) {
            throw "Installed fleet-watch.exe --version failed with exit code $LASTEXITCODE."
        }
        $cliVersion = ($versionLines | ForEach-Object { [string]$_ }) -join "`n"
        if ($versionLines.Count -ne 1 -or $cliVersion -notmatch '^Fleet Watch [0-9]+\.[0-9]+\.[0-9]+([-+][A-Za-z0-9.+-]+)? \(fleet-watch, rust, [A-Za-z0-9_]+/[A-Za-z0-9_]+\)$') {
            throw "Installed fleet-watch.exe --version returned invalid output."
        }
    } catch {
        $failure = $_
        foreach ($change in $changes) {
            try {
                if ($change.Backup) {
                    Move-Item -LiteralPath $change.Backup -Destination $change.Path -Force
                } elseif (Test-Path -LiteralPath $change.Path -PathType Leaf) {
                    Remove-Item -LiteralPath $change.Path -Force
                }
            } catch {
                Write-Warning "Rollback failed for '$($change.Path)' (backup '$($change.Backup)'): $_"
            }
        }
        throw "Failed to replace '$destPath'. Stop running daemon with 'fw-daemon --stop' and retry. Details: $failure"
    }
    foreach ($change in $changes) {
        if ($change.Backup) {
            # Windows can keep a running executable locked after the rename.
            Remove-Item -LiteralPath $change.Backup -Force -ErrorAction SilentlyContinue
        }
    }

    if (-not $NoPath) {
        $pathAdded = Add-DirToUserPath -TargetDir $InstallDir
        if ($pathAdded) {
            Write-Host "Added '$InstallDir' to User PATH (open a new terminal if commands are not yet found)."
        }
    }

    Write-Host ""
    Write-Host "Orbis $tag installed to $InstallDir"
    Write-Host "  CLI    : $cliVersion"

    if ($InstallService) {
        Write-Host "Registering background service (fw-daemon --install-service)..."
        & $daemonPath --install-service
        if ($LASTEXITCODE -ne 0) {
            throw "fw-daemon --install-service exited with code $LASTEXITCODE."
        }
    } else {
        Write-Host ""
        Write-Host "Next steps:"
        Write-Host "  1. Start the daemon in a terminal : fw-daemon --run"
        Write-Host "  2. Check health & diagnostics     : fleet-watch doctor --json"
        Write-Host "  3. Optional persistent startup    : fw-daemon --install-service"
    }
} finally {
    if (Test-Path -LiteralPath $tempRoot) {
        Remove-Item -LiteralPath $tempRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
} -Version $Version -InstallDir $InstallDir -Repo $Repo -BaseUrl $BaseUrl -DryRun ([bool]$DryRun) -InstallService ([bool]$InstallService) -NoPath ([bool]$NoPath)
