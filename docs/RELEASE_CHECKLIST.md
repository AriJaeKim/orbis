# Orbis Release Checklist

Use [CI](../.github/workflows/ci.yml) and the [release workflow](../.github/workflows/release.yml) for the target commit. Run commands from the repository root unless indicated.

## 1. Pre-Tag Verification

1. Match the proposed `v0.9.0` tag to [VERSION](../VERSION), the [README badge](../README.md) and [changelog notes](../CHANGELOG.md). Check the same version in these files.
   - [Rust workspace](../rust/Cargo.toml) and all 11 members (`fw-auth`, `fw-cli`, `fw-contract`, `fw-core`, `fw-daemon`, `fw-hooks`, `fw-http-proto`, `fw-mcp`, `fw-meters`, `fw-ml-onnx`, `fw-workspace-hack`).
   - `desktop/` and `mobile/` each have `package.json` and `package-lock.json`. Check both the top-level and root package versions in each lockfile.
   - [Tauri config](../desktop/src-tauri/tauri.conf.json), [desktop host](../desktop/src-tauri/Cargo.toml) and [Expo config](../mobile/app.json). Native [Android](../android/fw-app/AndroidManifest.xml) and [iOS](../ios/FleetWatchApp/project.yml) versions are separate from Expo. Raise the Android `versionCode` and the iOS `CURRENT_PROJECT_VERSION` in every release.
   - README counts must match the [feature catalog](FEATURE_CATALOG.md). For `0.9.0` these include 11 Rust crates, 74 MCP tools, 19 CLI commands and 79 desktop IPC commands.
2. Run the offline checks with Python 3.11+ on a clean checkout. Substitute the proposed tag for `vX.Y.Z`.
   ```bash
   python -I -B -X utf8 tools/check_release_docs.py --strict-release --tag vX.Y.Z
   python -I -B -X utf8 tools/check_docs_links.py
   python -I -B -X utf8 -m unittest discover -s tests -p "test_oss_*.py" -v
   python -I -B -X utf8 -m unittest discover -s tests -p test_release_workflow.py -v
   ```
3. Linux builds need the `lld` linker (`sudo apt-get install lld`). Run Rust checks and confirm the applicable CI jobs pass on the target commit. Review `changes` and the `smoke` matrix, then check `Rust (Linux)` (`rust-linux`), `Desktop Rust and frontend` (`desktop`) and `macOS compatibility` (`macos-compat`) where selected.
   ```bash
   cargo clippy --manifest-path rust/Cargo.toml --workspace --locked --all-targets -- -D warnings
   cargo test --manifest-path rust/Cargo.toml --workspace --locked
   ```
   The history speed test is ignored in normal runs, because it measures wall-clock time. Run it alone on an idle computer:
   ```bash
   cargo test --manifest-path rust/Cargo.toml -p fw-daemon --release ninety_day_scorecard_p95 -- --ignored
   ```
4. Dry-run `release.yml` via `workflow_dispatch`. The optional tag labels artifacts and defaults to `v0.0.0-<short-sha>`. Check `docs`, `linux`, `windows`, `macos`, `android-apk` and `ios-ipa`. Confirm `publish-release` verifies `SHA256SUMS.txt` and uploads `release-bundle`. Only a `v*` tag push publishes a GitHub Release.
5. Review [LICENSE](../LICENSE), [NOTICE](../NOTICE) and [LICENSING.md](LICENSING.md).

## 2. Binary Build & Checksum Commands

### Native Rust Binaries

For a local build with locked dependencies, run the following command. Release jobs use [the Cargo runner](../tools/release-cargo.cjs) with `cargo-auditable` 0.7.8 for both native binaries and Tauri bundles. Windows uses [the command wrapper](../tools/release-cargo.cmd) for Tauri.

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

From `desktop/`, run `npm ci` with Node.js 22. For a local build, pass `--locked` through to Cargo.

- Linux — `npm run tauri -- build --bundles deb,appimage -- --locked`
- Windows — `npm run tauri -- build --bundles msi,nsis -- --locked`
- macOS (Apple Silicon) — `npm run tauri -- build --bundles dmg --target aarch64-apple-darwin -- --locked`

### Mobile artifacts

- [Android](../android/README.md) — `android-apk` runs `python3 -I -B -X utf8 android/fw-app/build_fw_apk.py --unsigned`. Check `Orbis-android.apk` and `fleet-watch.apk` against the same digest. Both require signing before installation. The legacy companion uses `android/build_apk.py`.
- [iOS](../ios/README.md) — `ios-ipa` builds the unsigned archive and IPA from `ios/FleetWatchApp/project.yml` when present. Sign the IPA before installation.

### Checksum Generation & Verification

Each platform job writes a `.sha256` file per asset. In the extracted `release-bundle` directory, verify all original files before signing or installing.

```bash
sha256sum -c SHA256SUMS.txt          # Linux or Git Bash
shasum -a 256 -c SHA256SUMS.txt     # macOS
```

In PowerShell, compare `Get-FileHash -Algorithm SHA256 -LiteralPath .\Orbis-android.apk` with its entry in `SHA256SUMS.txt`. A signed copy needs a new digest.

## 3. Signing & Notarization Prerequisites

Use unsigned mobile artifacts for build verification. Before commercial distribution, arrange platform signing outside the repository. Keep keys and certificates out of source control.

- **macOS (`.dmg`, `.app`, and native binaries):**
  - Apple Developer ID Application certificate (`.p12`) and certificate password.
  - Hardened Runtime enabled and Apple notarization credentials (`APPLE_ID` / App Store Connect API key, team ID) for `xcrun notarytool` + `xcrun stapler`.
- **Windows (`.msi`, `.exe`, and native binaries):**
  - Authenticode code-signing certificate (EV/OV or Azure Trusted Signing / HSM) and RFC 3161 timestamp server URL.
- **Linux (`.deb`, `.AppImage`, `.tar.gz`):**
  - Publish `SHA256SUMS.txt` (and optional detached GPG/Ed25519 signature) alongside the release assets.
- **Android / iOS:**
  - Android requires the app signing key for direct APK distribution.
  - iOS requires an Apple Distribution certificate and provisioning profile for distribution.

### Separate signed update channel

GitHub asset checksums cover the downloaded files. The [signed update channel](UPDATES.md) uses `tools/release.py` and an Ed25519 key matching `rust/assets/update_key.pub`. Verify its output with `python -I -B -X utf8 tools/release.py verify --out OUTPUT`. The CLI checks a signed manifest offline with `fleet-watch update --verify-manifest MANIFEST --pubkey PUBLIC_KEY --artifact PACKAGE`.

## 4. Upgrade to 0.9.0

Before replacing 0.8.2, stop the daemon and back up the state directory on each host. Upgrade linked hosts together. After restart, verify `/v1/live`, peer `in_sync` status and access from paired devices. Check connectivity before pairing again if the browser cannot verify a saved session.

### Earlier upgrade steps

1. **Upgrading from `0.8.1`:** `0.8.2` reads `0.8.1` state and key files without a migration. Stop the `0.8.1` daemon before replacing binaries on each host, and verify `/v1/live` and peer `in_sync` status after restart.
   - Upgrade linked computers together before pinning a routing tier to a model that only discovery lists. `0.8.1` peers reject that settings copy with `invalid_auto_routing_model_for_tier`.
   - Plan for secret prompts to be unavailable. This build cannot confirm an owner on the computer, so `request_secret` fails with `503 owner_confirmation_unavailable`. Answer T3 approvals and questions in T3.
   - Review hooks and scripts that run destructive or computed commands. The command guards block or ask about more of them.
   - Review saved Catch Up caps and five-hour reserves. They can now hold workers that previously started.
2. **Upgrading from `0.8.0`:** Upgrading from `0.8.0` to `0.8.1` or later keeps existing state and key formats intact. Upgrade linked computers together before saving new `0.8.1` routing tiers, model pins, or efforts (`0.8.0` peers reject config sync snapshots containing new tiers with `unsupported_config_field`, and new model pins or efforts with `invalid_auto_routing_model_for_tier` / `invalid_auto_routing_effort_for_tier`). Review any previously saved Pro Routing Rules before restarting (they now execute in Auto dispatch when enabled) and note that Burn mode now enforces the 85% hard cap. Stop the `0.8.0` daemon before replacing binaries on each host, and verify `/v1/live` and peer `in_sync` status after restart.
3. **Upgrading from `0.7.0`:** Upgrade linked computers together and keep system clocks within 5 seconds of each other (`0.8.0+` peer metadata reconciliation rejects peer timestamps more than 5 seconds ahead). When `backlog_main = lease_leader` is set, `0.8.0+` replicates backlog claims alongside failover leases. Finish or release active backlog claims before stopping daemons so mixed-version peers do not race on claims or configuration deltas.
4. **Review Colab runtime budgets.** Single-runtime Colab starts use the managed pool with per-runtime CU caps (blank defaults to `10` on T4, `25` on L4, and `50` on H100/A100/G4) inside the shared daily budget. Set an explicit per-runtime cap in the dashboard if a T4 or L4 workload needs more than the default reservation.
5. **Do not share one state directory between versions.** Stop every older daemon on a shared state directory before starting `0.9.0`.
6. **Do not announce `fw-daemon --apply-slot`.** It refuses every bundle until the TUF root keys are provisioned in `rust/assets/tuf_root.json`. Install `0.9.0` with the archives or installers.

## 5. Rollback Procedure

To return from 0.9.0 to 0.8.2, stop all affected daemons, restore the pre-upgrade backup and reinstall the matching 0.8.2 binaries. Review any device revocations made since the backup. Verify peer and mobile access again. Older daemons lack device keys and peer session renewal.

1. **Published GitHub Release defect:**
   - Do **not** overwrite or re-tag an already published `vX.Y.Z` tag.
   - Mark the faulty GitHub Release as a pre-release (or note the known issue in its release body) and cut a forward patch release (`vX.Y.(Z+1)`) once the fix is verified.
2. **Prepare a downgrade from 0.8.2 to 0.8.1 before reinstalling**
   - If you used Set up this computer, set `role` to `local_only` and `incoming` to `{"allow": false}`, then plan and apply. `0.8.1` ignores `onboarding/policy.json`, so its sender, provider, model and project limits stop applying. Review peer trust, shared projects and service sharing on each computer before starting `0.8.1`.
   - Set the `model` of each built-in routing rule to `auto` or a `0.8.1` built-in model for that tier, in its original lowercase spelling. `0.8.1` rejects pins that only discovery lists, and its settings store then fails with `StoreUnavailable`.
   - Turn off `always_delegate` and let pending Account Watch research workers finish. Handle held posts in the thread so `0.8.1` does not retry them.
   - Let worktree removals finish. `0.8.1` cannot read a removal record that contains `admin_removed`.
   - Save any hand-edited JSON settings as UTF-8 without a byte order mark, and set boolean environment switches to `1` or `0`.
   - Keep `peer_identity/host_key.json`, `peer-links/`, and `auth/` in place (`0.8.2` keeps the `0.8.1` on-disk key formats).
3. **Prepare a downgrade from 0.8.1 to 0.8.0 before reinstalling**
   - Before stopping `0.8.1`, ensure built-in routing rules with IDs `light`, `standard`, and `complex` all exist, each on its matching tier (no `trivial`, `deep`, or `critical` tiers or IDs), set each rule's `model` to `auto` or a `0.8.0`-valid pin, and set `effort` to the tier default — `0.8.0`'s toggle loader rejects unknown tiers, missing built-in IDs, or `0.8.1`-only model/effort combinations (such as `claude-opus-5-6`, `gemini-helium` on `standard`/`complex`, or `light` + `medium`) with `StoreUnavailable`.
   - If you saved custom `classifier_label` fields in auto-policy categories, remove `classifier_label` from the policy file before starting `0.8.0` — `0.8.0`'s `TaskCategory` uses `deny_unknown_fields` and returns `StoreUnavailable`.
   - Keep `peer_identity/host_key.json`, `peer-links/`, and `auth/` in place (`0.8.1` keeps the `0.8.0` on-disk key formats).
4. **Prepare a downgrade from 0.8.0 to 0.7.0 before reinstalling**
   - Clear any custom Colab `per_runtime_cu_cap` override in the dashboard and stop any managed Colab workers via their lease controls so `0.7.0` reads the settings file cleanly.
   - If you selected the `material` (Material 3) interface style, switch back to `gallery`, `instrument`, or `glass` before stopping `0.8.0` (otherwise `0.7.0` rejects `ui_theme.json` until it is edited or removed).
   - If you use failover or `backlog_main = lease_leader`, prepare the whole group in the exact order documented in [Peer Nodes — Claims that follow the failover lease](PEER_NODES.md#claims-that-follow-the-failover-lease):
     1. **Only if `backlog_main = lease_leader` is set:** finish or release live claims first, then reconcile the current lease leader while `lease_leader` is still set, and only then switch `backlog_main` to that leader as the fixed Main (`fleet-watch backlog main local` on it, `fleet-watch backlog main COMPUTER` on each other member) and end any taken-over claims. (Groups using schedule failover with an existing fixed backlog Main keep their existing Main routing.)
     2. Stop every linked daemon and back up `failover-leases.json` and `backlog.sqlite3`. **Keep `failover-leases.json`** (it holds members, epoch, and schedule reservations); delete **only** top-level `owner_epoch`, top-level `handoff_epoch`, and `local.lease.backlog` (fields `0.7.0` rejects with `deny_unknown_fields`).
     3. If using a GitHub or R2 witness, delete only its top-level `backlog` field (do not delete the witness record).
     4. If `backlog_main = lease_leader` was used, clear replication state from `backlog.sqlite3` on each member (`DELETE FROM replicated_claims;`).
   - Keep `peer_identity/host_key.json`, `peer-links/`, and `auth/` in place (`0.8.0` keeps the `0.7.0` on-disk key formats).
5. **Native binaries and desktop app**
   - Stop the daemon and desktop app. Preserve the state directory.
   - Verify the previous known-good archive or installer against its own `SHA256SUMS.txt` and reinstall it using [Setup](SETUP.md).
   - Only if you are restoring an older pre-upgrade `auth/` backup or resetting browser login: keep the daemon stopped, run `fleet-watch auth init` (if `auth/` was moved aside) or `fleet-watch auth reset-password` (if restoring an older backup) to invalidate restored sessions, save the new recovery codes privately, and confirm `fleet-watch auth status` reports enabled before restarting.
   - Restart the daemon and check `fw-daemon --status --json` and `fleet-watch doctor --json`. Verify browser sign-in if enabled.
