# Orbis v0.8.2 architecture

Orbis turns provider usage readings into pace estimates and alerts. It keeps readings and configuration on the operator's machine and supports headless and desktop workflows. Burn mode is an explicit per-provider setting.

## System overview

```mermaid
flowchart LR
    P["Local provider CLIs and saved meters"] --> M["fw-meters"]
    M --> D["fw-daemon"]
    D --> S["Local snapshots and state"]
    C["fleet-watch CLI"] -->|Reads snapshots| S
    A["Desktop Tauri app"] -->|Optional live view over loopback| D
    A -->|Offline snapshot| C
    S --> X["fw-mcp tools by profile and permission"]
    X --> E["Local MCP clients"]
    D --> B["Optional Phone PWA bridge"]
    B -->|Operator-enabled Tailscale access| F["Phone browser"]
    H["Agent clients"] --> J["fw-hook-shim"]
    J --> S
    D --> R["Schedules and Auto routing"]
    R --> O["Configured local LLM, Colab, or cloud provider"]
    C --> K["fw-core"]
    D --> K
```

- [`fw-core`](../rust/crates/fw-core/) provides shared data contracts, pacing logic, local storage and signing primitives. [`fw-daemon`](../rust/crates/fw-daemon/) runs the background watcher and publishes local snapshots. [`fw-meters`](../rust/crates/fw-meters/) provides provider meter adapters.
- [`fw-cli`](../rust/crates/fw-cli/) provides headless status, pace, watch and diagnostic commands. [`fw-hooks`](../rust/crates/fw-hooks/) implements native hooks and status lines.
- [`fw-mcp`](../rust/crates/fw-mcp/) serves tools over local stdio. The default `implementation` profile includes the full catalog, subject to caller permissions. Use `--tool-profile research` for [read-only setup](SETUP.md#read-only-mcp-without-a-watcher).
- [Desktop](../desktop/) pairs a React and TypeScript UI with a Tauri Rust host. Its dashboard reads the local daemon or uses the bundled native CLI to inspect saved state. The separate live view uses the daemon's authenticated loopback API when available and falls back to a saved snapshot.

## Security and privacy

- **Local-first, with no Orbis cloud lock-in.** Local state and offline license checks require no Orbis cloud account. Configured provider integrations follow the provider's own service boundaries. [Gemini](../README.md) readings are opt-in through provider configuration.
- **Loopback by default.** The daemon HTTP API is opt-in, binds to IPv4 loopback and requires a bearer token for protected routes. Keep the local endpoint record private. The [Phone PWA bridge](../rust/crates/fw-daemon/src/phone_pwa.rs) is separate and authenticates attachment requests. Remote access requires explicit enablement and an operator-pinned Tailscale bind address.
- **Offline Ed25519 licensing.** The [license checker](../rust/crates/fw-cli/src/license.rs) verifies signed license files locally with a public key separate from the update key. With enforcement enabled, expiry yields a read-only fallback (`read_only_grace`) with no second expiry in the checker. The caller applies the restrictions for that mode. Paid entitlements follow the signed expiry.
- **OSS privacy guard.** The [guard](../tests/test_oss_privacy_guard.py) scans tracked paths and contents for recognizable credentials, private paths and endpoints, internal identifiers, and local state files. Review Markdown for identifying details as well, since some identifier checks exempt prose.

## Verification and release

1. **CORE.** The [verifier](../tools/verify.py) runs Rust and product tests and writes a receipt for the tested commit. See the [contributor guide](../CONTRIBUTING.md).
2. **Privacy gate.** Hosted smoke checks include the OSS privacy guard. Run it from the checkout root with `python -I -X utf8 -m unittest discover -s tests -p test_oss_privacy_guard.py`.
3. **Signed updates.** Maintainers build full and patch packages with [`tools/release.py`](../tools/release.py) and sign the update manifest with Ed25519. The [updater](UPDATES.md) verifies the signature and SHA-256 hashes before replacing files and keeps a backup for rollback. Applying an update requires an explicit command. Desktop installer signing follows a [separate runbook](commercial/desktop-packaging-and-signing.md).
