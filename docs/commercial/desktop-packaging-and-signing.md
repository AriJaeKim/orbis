# Desktop packaging and signing runbook (Orbis, Tauri v2)

This runbook covers how to package and sign the Orbis desktop app (`desktop/`) for Windows, macOS and Linux, and how to roll a release back. It holds no secrets. Every signing step is a placeholder that names the operator's offline key store, so nothing in this file signs anything when read or run by an agent. Agents never run the signing commands. A release operator runs them by hand on the signing machine.

## 0. Gate: static bundle-config check (no build needed)

Run both checks from the repository root before tagging the release commit.

```text
python -I -B -X utf8 tools/check_tauri_bundle_config.py
python tools/tauri_release_package.py --check
```

Both commands accept `--json` and must exit with code 0. The release check adds Windows packaging requirements, including both NSIS and MSI targets, and rejects a development CSP (`devCsp`). It validates the configuration without building or staging installers.

The bundle check reads `desktop/src-tauri/tauri.conf.json` (including inline `app.security.capabilities`), `desktop/package.json`, `desktop/src-tauri/Cargo.toml` and `desktop/src-tauri/capabilities/*.json` and `*.toml` (a `*.json5` capability fails closed, because the check cannot parse it). A section of the wrong type, such as `"bundle": []`, fails its check with a message instead of crashing. It runs no cargo, npm or tauri command and opens no network connection. It fails when any of the following is true:

| Check | Fails when |
|---|---|
| identity | `identifier` is not reverse-DNS, is a template placeholder, or ends in `.app`; `productName` is empty; the three versions differ or are not semver; `version` points at a JSON file outside `desktop/` |
| icons | `bundle.icon` is empty, lists a file that is not on disk, or lists a path outside `desktop/src-tauri/` (`../` escape or external absolute path) |
| csp | `app.security.csp` is missing, has no `default-src`, allows `'unsafe-eval'`, or allows any source outside the allowlist: `'self'`, `'none'`, `'unsafe-inline'`, nonces, hashes, the schemes `ipc:` `asset:` `tauri:` `data:` `blob:` (bare or `://localhost`), and the hosts `ipc.localhost`, `tauri.localhost`, `asset.localhost` (bare or `http(s)://`, no port). Scheme-less hosts (`evil.example.com`, `*.evil.com`, `evil.com:443`) and other schemes (`ftp:`) fail |
| remote | a capability (file or inline) sets `remote.urls`, or an `app.windows[].url` loads anything but local content |
| updater | `plugins.updater` is configured, `bundle.createUpdaterArtifacts` is on, `tauri-plugin-updater` / `@tauri-apps/plugin-updater` is a dependency (also under a renamed key with `package = "tauri-plugin-updater"`, a `target.*` table, or an `npm:@tauri-apps/plugin-updater` alias), or a capability grants `updater:*` |
| privacy | telemetry markers (sentry, analytics, posthog, and so on) appear, the npm license is not `MIT`, `private` is not true, the Cargo license is not `MIT`, or `publish` is not false |

Do not package a commit that fails this gate. Fix the config in a PR and run the gate again.

Orbis ships with no built-in auto-updater. Users receive updates through the channel in section 5, never through a Tauri endpoint baked into the binary.

## 1. Version bump (one source of truth per release)

1. Set the same semver in `desktop/package.json`, `desktop/src-tauri/Cargo.toml` (`[package] version`) and `desktop/src-tauri/tauri.conf.json` (`version`). The gate fails on any drift.
2. Run `npm install` in `desktop/` to refresh `package-lock.json`. From the repository root, run `cargo update --manifest-path desktop/src-tauri/Cargo.toml -p fleet-watch-desktop` to refresh `desktop/src-tauri/Cargo.lock`. Commit both lockfiles.
3. Tag the commit only after both checks in section 0 and the desktop tests pass on that exact SHA.

## 2. Build per platform

Build each platform on a clean machine from the tagged SHA, with no local changes. `npm run tauri build` runs `beforeBuildCommand` (`npm run build`), compiles the app binary, signs it when signing is configured (section 3), and only then packs it into the installers. For a release build, signing must be configured before this step, because the installers embed the app binary: signing only the finished `.msi`/`.exe`/`.dmg` afterwards leaves the app inside unsigned. The commands below produce **unsigned test builds** only.

| Platform | Targets | Command (unsigned build) | Output under `desktop/src-tauri/target/release/bundle/` |
|---|---|---|---|
| Windows | NSIS installer, MSI | `npm run tauri build -- --bundles nsis,msi` | `nsis/*.exe`, `msi/*.msi` |
| macOS | .app, DMG | `npm run tauri build -- --bundles app,dmg` | `macos/*.app`, `dmg/*.dmg` |
| Linux | AppImage, deb | `npm run tauri build -- --bundles appimage,deb` | `appimage/*.AppImage`, `deb/*.deb` |

Notes per platform:

- **Windows.** MSI building needs WiX, which the Tauri CLI downloads on first use, and it runs only on Windows. Choose the NSIS `installMode` (`currentUser` or `perMachine`) once and keep it, because changing it between releases leaves two installs side by side. Before the first public release, pin `bundle.windows.wix.upgradeCode` in `tauri.conf.json` to a GUID generated once and never change it. Without it, Tauri derives the code from `productName`, so a product rename would make Windows treat the next MSI as a different app. Also decide `bundle.windows.allowDowngrades` (Tauri's default is `true`, which lets a lower version install over a higher one) and record the choice, because the rollback in section 6 depends on it.
- **macOS.** Build on macOS, once for each architecture (`--target aarch64-apple-darwin`, `--target x86_64-apple-darwin`) or once with `--target universal-apple-darwin`. Gatekeeper blocks an unsigned or unnotarized DMG on users' machines.
- **Linux.** Build AppImage on the oldest glibc you support, because the AppImage runs only on that glibc or newer. The deb package depends on the system `libwebkit2gtk-4.1`.

Record a SHA-256 for every artifact right after the build; for a release build these are the signed artifacts (`certutil -hashfile <file> SHA256` on Windows, `shasum -a 256 <file>` on macOS, `sha256sum <file>` on Linux).

## 3. Offline signing: two separate keys

A release uses two key families. They must never share a machine, a vault entry, an environment variable or a CI secret.

| Key | What it signs | Where it lives | Who uses it |
|---|---|---|---|
| **Release (code-signing) key** | The shipped binaries and installers: Authenticode for `.exe`/`.msi`, Apple Developer ID plus notarization for `.app`/`.dmg`, a detached GPG signature for AppImage/deb | Hardware token or HSM on the offline signing machine | Release operator, by hand |
| **License key** | Customer license files and entitlements that the app verifies at runtime | A separate offline vault on a different machine; the app embeds only its public half | License issuer, by hand |

### Signing order: inner binaries first, then the installers

Each installer contains the app binary, so the binary must be signed **before** it is packed. Tauri does this when signing is configured at build time: it signs the app executable (and, on Windows, the NSIS uninstaller), builds the installers around the signed binary, and then signs the installers. Pick one of two set-ups per platform:

- **A. Build on the signing host.** Run the release `npm run tauri build` on the offline signing machine, where the token is plugged in. Hand it the tagged source (or a verified source archive), not a prebuilt binary.
- **B. Build elsewhere, sign through a remote signer or HSM.** The build machine calls a signing service whose key never leaves the HSM or cloud key vault. The build machine holds only a credential to request signatures, never the private key.

Platform configuration (placeholders only):

- **Windows.** Either set `bundle.windows.certificateThumbprint` (with `digestAlgorithm: "sha256"` and `timestampUrl`) so Tauri calls `signtool` with the token-backed certificate from the store (set-up A), or set `bundle.windows.signCommand` to a command that sends `%1` to the remote signer or HSM client (set-up B). Tauri runs it for the app `.exe`, the uninstaller and each installer.
- **macOS.** Set `bundle.macOS.signingIdentity` (or `APPLE_SIGNING_IDENTITY` on the build host) to the Developer ID Application identity, and provide the notarization credentials (`APPLE_API_KEY` / `APPLE_API_ISSUER` / `APPLE_API_KEY_PATH`, or `APPLE_ID` / `APPLE_PASSWORD` / `APPLE_TEAM_ID`) only on the signing host. Tauri signs the `.app` with the hardened runtime, notarizes it, and then builds the DMG from the signed `.app`. If the DMG itself carries no stapled ticket afterwards, sign, notarize and staple the DMG with the manual commands below. If you re-sign an `.app` by hand, rebuild the DMG afterwards; never re-sign only the DMG.
- **Linux.** AppImage and deb are not code-signed by the bundler. Sign the finished artifacts with a detached GPG signature after the build (step 4 below).

Rules:

1. The app binary contains only the license **public** key. A private key is never committed, never in `tauri.conf.json`, never in an environment variable that a build reads, and never in this repo. `.key`, `.pem` and `.env*` are high-risk paths in the review policy.
2. The release key never leaves the token, HSM or key vault. With set-up A the build runs where the token is; with set-up B the build machine only requests signatures. Never export the key to a `.pfx` on a build machine.
3. The signing host checks the source it builds against the tagged SHA before it builds or signs anything.
4. Manual signing commands, with placeholders only, for the cases the bundler does not cover (signing the outer installers again, Linux, or verifying). The operator runs them; agents do not:
   - Windows, token certificate in the store: `signtool sign /fd SHA256 /tr <RFC3161 timestamp URL> /td SHA256 /sha1 <certificate thumbprint> <artifact>`. With a CSP/KSP token: `signtool sign /fd SHA256 /tr <RFC3161 timestamp URL> /td SHA256 /f <public cert .cer> /csp "<provider name>" /kc <key container> <artifact>`. Then `signtool verify /pa /all <artifact>`. Do not use `/f <file>.pfx`, which needs the private key in a file.
   - macOS (only if not signed by the bundler): `codesign --sign "<Developer ID Application identity>" --options runtime --timestamp <app>`, then rebuild the DMG from that `.app`, sign the DMG with `codesign --sign "<Developer ID Application identity>" --timestamp <dmg>`, then `xcrun notarytool submit <dmg> --keychain-profile <profile> --wait`, then `xcrun stapler staple <dmg>`.
   - Linux: `gpg --local-user <release key id> --armor --detach-sign <artifact>`.
5. Do not use Tauri's updater signing key (`TAURI_SIGNING_PRIVATE_KEY`). Fleet Watch has no built-in updater, and the gate fails if one is configured.
6. After signing, record the SHA-256 of each signed artifact. The signed file has a new hash.

## 4. Pre-release verification

- [ ] The gate (section 0) passed on the tagged SHA.
- [ ] The desktop tests and the headless contract tests passed on the same SHA.
- [ ] Every artifact is signed and its signature verifies, including the binary inside each installer:
  - Windows: `signtool verify /pa /all <installer>`, and after a test install `signtool verify /pa "<install dir>\<app>.exe"`.
  - macOS: `codesign --verify --deep --strict -vv <app>`, `spctl -a -vv -t exec <app>`, `spctl -a -vv -t open --context context:primary-signature <dmg>`, and `xcrun stapler validate <dmg>`.
  - Linux: `gpg --verify <artifact>.asc <artifact>`.
- [ ] On a clean VM for each OS, the app installs, launches, shows the main window, and uninstalls cleanly.
- [ ] The app makes no outbound network calls at launch (watch it with the platform firewall or a proxy).
- [ ] The release notes, the signed SHA-256 list and the build record are stored with the release.

## 5. Distribution

Publish signed artifacts only through the commercial channel (customer portal or direct download behind license entitlement). Keep the previous release's signed artifacts and hash list available for the rollback in section 6.

## 6. Rollback checklist

Use this when a shipped release has to be pulled. None of these steps needs a signing key, because the previous release's artifacts are already signed.

- [ ] **Stop distribution.** Remove the bad version's download links from the channel. Do not delete its artifacts or hashes, because they are evidence.
- [ ] **Re-point to the previous release.** Restore the previous version's signed artifacts and SHA-256 list as the current download. Check the hashes against the stored list before you publish.
- [ ] **Downgrade path.** Check the `bundle.windows.allowDowngrades` value the bad release shipped with (section 2). With Tauri's default (`true`) the previous installer installs over the bad one; with `false`, NSIS and MSI refuse a lower version and users must uninstall first. Either way, the cleaner path is to ship the previous code as a new, higher patch version (for example 0.1.2 that contains 0.1.0's code), signed and gated like any other release. Prefer the higher patch version. Keep `bundle.windows.wix.upgradeCode` unchanged, or the MSI installs side by side instead of upgrading.
- [ ] **macOS.** Replacing the `.app` is enough. If the bad build was notarized, it stays notarized. If it was harmful, ask Apple to revoke the ticket.
- [ ] **Linux.** Republish the previous AppImage, and the deb with a higher version if a package repository serves it.
- [ ] **License keys.** A rollback never rotates the license key. Rotate it only if the license private key is suspected compromised, and run that as its own incident.
- [ ] **Release key.** If the release key is suspected compromised, revoke the certificate with the CA or Apple, re-sign the previous release with a new key, and treat it as a security incident, not a rollback.
- [ ] **Record.** Write the bad version, the restored version, the hashes, the time and the reason in the release log.

## 7. What agents may and may not do

- May: run the gate in section 0, run tests, edit configs in a PR (including placeholder signing settings with no secrets), and build **unsigned** artifacts on a test machine.
- May not: run any signing, notarization or publishing command, read or move key material, or change the distribution channel. Those steps are the release operator's alone.
