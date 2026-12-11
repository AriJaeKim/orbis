# Orbis Release Checklist

Concise maintainer checklist for cutting a cross-platform Orbis release (Windows, macOS, Linux, plus mobile artifacts) via [release.yml](../.github/workflows/release.yml) and [ci.yml](../.github/workflows/ci.yml).

## 1. Pre-Tag Verification

1. **Align version numbers** across all manifests before tagging `vX.Y.Z`:
   - [VERSION](../VERSION)
   - [desktop/package.json](../desktop/package.json)
   - [desktop/src-tauri/tauri.conf.json](../desktop/src-tauri/tauri.conf.json)
   - [desktop/src-tauri/Cargo.toml](../desktop/src-tauri/Cargo.toml)
   - Workspace crates under [rust/Cargo.toml](../rust/Cargo.toml) (`fw-core`, `fw-hooks`, `fw-meters`, `fw-cli`, `fw-daemon`, `fw-mcp`)
2. **Run local static and privacy checks** on a clean working tree:
   ```bash
   python -I -X utf8 tools/check_docs_links.py
   python -I -X utf8 -m unittest discover -s tests -p test_oss_privacy_guard.py -v
   python -I -X utf8 -m unittest discover -s tests -p test_release_workflow.py -v
   ```
3. **Verify Rust lints and tests** (and confirm CI `smoke`, `rust-linux`, and `rust-macos` are green on the target commit):
   ```bash
   cargo clippy --manifest-path rust/Cargo.toml --workspace --locked --all-targets -- -D warnings
   cargo test --manifest-path rust/Cargo.toml --workspace --locked
   ```
4. **Dry-run the release workflow** via `workflow_dispatch` on [release.yml](../.github/workflows/release.yml) with an optional test label (or blank for `v0.0.0-<sha>`). Confirm all platform jobs upload artifacts and `publish-release` verifies `SHA256SUMS.txt` without publishing a GitHub Release.
5. **Confirm legal and notice files** (`LICENSE`, `NOTICE`, and [LICENSING.md](LICENSING.md)) are present and current.

## 2. Binary Build & Checksum Commands

### Native Rust Binaries

All four native CLI/daemon binaries are built from the workspace with locked dependencies:

```bash
cargo build --manifest-path rust/Cargo.toml --release --locked \
  -p fw-daemon -p fw-cli -p fw-hooks -p fw-mcp
```

Expected outputs in `rust/target/release/` (with `.exe` suffix on Windows):

| Crate | Binary |
|---|---|
| `fw-daemon` | `fw-daemon` |
| `fw-cli` | `fleet-watch` |
| `fw-hooks` | `fw-hook-shim` |
| `fw-mcp` | `fw-mcp` |

### Tauri v2 Desktop Bundles

From `desktop/` (after `npm ci`):

- **Linux:** `npm run tauri -- build --bundles deb,appimage`
- **Windows:** `npm run tauri -- build --bundles msi,nsis`
- **macOS:** `npm run tauri -- build --bundles dmg`

### Checksum Generation & Verification

Generate and verify per-artifact and aggregate checksums (`SHA256SUMS.txt`):

```bash
# Linux / Git Bash
sha256sum <artifact> > <artifact>.sha256
sha256sum -c SHA256SUMS.txt

# macOS
shasum -a 256 <artifact> > <artifact>.sha256
shasum -a 256 -c SHA256SUMS.txt
```

```powershell
# Windows PowerShell
Get-FileHash -Algorithm SHA256 <artifact>
```

## 3. Signing & Notarization Prerequisites

Unsigned CI artifacts are suitable for internal testing and dry runs. Before distributing commercial builds to end users, configure the following out-of-band secrets (never commit keys or certificates to the repository):

- **macOS (`.dmg`, `.app`, and native binaries):**
  - Apple Developer ID Application certificate (`.p12`) and certificate password.
  - Hardened Runtime enabled and Apple notarization credentials (`APPLE_ID` / App Store Connect API key, team ID) for `xcrun notarytool` + `xcrun stapler`.
- **Windows (`.msi`, `.exe`, and native binaries):**
  - Authenticode code-signing certificate (EV/OV or Azure Trusted Signing / HSM) and RFC 3161 timestamp server URL.
- **Linux (`.deb`, `.AppImage`, `.tar.gz`):**
  - Publish `SHA256SUMS.txt` (and optional detached GPG/Ed25519 signature) alongside the release assets.
- **Android / iOS:**
  - Android: release upload keystore (CI builds unsigned APKs via `android/fw-app/build_fw_apk.py --unsigned`).
  - iOS: Apple Distribution certificate and provisioning profile (CI builds unsigned `.xcarchive`/`.ipa` with `CODE_SIGNING_ALLOWED=NO`).
- **Signed package updates:**
  - Owner Ed25519 signing key matching `rust/assets/update_key.pub` (see [UPDATES.md](UPDATES.md)).

## 4. Rollback Procedure

1. **Published GitHub Release defect:**
   - Do **not** overwrite or re-tag an already published `vX.Y.Z` tag.
   - Mark the faulty GitHub Release as a pre-release (or note the known issue in its release body) and cut a forward patch release (`vX.Y.(Z+1)`) once the fix is verified.
2. **Installed Python/skill package rollback:**
   - Restore the previously verified native archive or desktop installer. Preserve the state directory and confirm daemon status after restart. See [Updates](UPDATES.md).
3. **Native binaries & desktop app rollback:**
   - Stop any running `fw-daemon` process and desktop app.
   - Re-download the previous known-good release archive/installer, verify its digest against that release's `SHA256SUMS.txt`, and reinstall (see [SETUP.md](SETUP.md)).
