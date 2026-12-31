# Orbis release packaging

Use a clean checkout with the release version synchronized across the repository.
Run the release documentation gate before publishing. Use separate empty staging
directories for Windows and Android so each has its own SHA256SUMS.txt.

## Windows

Use the Windows Tauri prerequisites, cargo-auditable, Node, Python 3.11+ and the repository Rust toolchain.
From the repository root in PowerShell, stop on the first failure.

~~~powershell
$env:CARGO_BUILD_JOBS = '4'
node tools/release-cargo.cjs build --manifest-path rust/Cargo.toml --release --locked -p fw-daemon -p fw-cli -p fw-hooks -p fw-mcp
npm.cmd --prefix desktop ci
npm.cmd --prefix desktop run tauri -- build --bundles msi,nsis --runner "$PWD/tools/release-cargo.cmd" -- --locked
python -B tools/tauri_release_package.py --stage-dir out/windows --artifacts-dir desktop/src-tauri/target/release/bundle
python -B tools/tauri_release_package.py --verify-dir out/windows
~~~

Use the npm entry point. Calling the Tauri binary directly bypasses the Windows
resource map. The four native programs come from rust/target/release and must
match the desktop architecture. The installers are unsigned for this release.
Staging verifies artifact hashes, not the contents of an installed product.

On an isolated Windows test account with Windows Script Host and WMI enabled,
test each installer separately. Confirm fw-daemon.exe, fleet-watch.exe,
fw-hook-shim.exe and fw-mcp.exe beside the desktop executable. Start the daemon
with --start --json, upgrade in place, and verify --status --json. Repeat with
a stopped daemon and verify it stays stopped. Uninstall with the daemon running
and confirm it exits and a sentinel in %USERPROFILE%\.fleet-watch survives.
Do not opt into hooks, MCP or persistent startup for a fresh installation.

## Android

Build the native Expo Android release from mobile with the Android SDK.
The Expo dependency tree includes optional DOM support. Android autolinking
excludes both WebView packages. Check the final APK independently. With SDK
build-tools (`aapt` and `apksigner`) and cmdline-tools (`apkanalyzer`) on PATH, run the following after signing with the release key.

~~~powershell
python -B tools/verify_android_apk.py path/to/signed.apk --require-release-sig --output-dir out/android
~~~

Without --output-dir the command only verifies. Without --require-release-sig
it permits unsigned builds for local checks. The signature check rejects debug
DNs and does not establish the identity of the publisher. Compare the certificate
fingerprint with the release key separately. The expected versionName defaults
to the repository VERSION file. Use --expected-version to override it.
The verifier requires the exact Android versionCode in `mobile/app.json` and
target SDK 36. Override them with `--expected-code` and `--expected-target-sdk`.
Both profiles disable backup. The default `--profile private-http` requires
cleartext traffic enabled. Use `--profile https-only` for builds that disable it.
The scanner checks package and class references, entry names, the manifest
and autolinking data. Stock React Native accessibility labels are allowed.
The scanner cannot identify obfuscated dependencies or inspect nested archives.
Publish only the verified Orbis-android.apk and its matching digest.
