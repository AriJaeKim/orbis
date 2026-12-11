# Orbis (Burn Track)

Orbis runs on your machine and helps a lead decide which AI agent work can start, what should wait for quota, and whether a change has the evidence to ship. It combines a local usage watcher and desktop dashboard with opt-in dispatch, collaboration, and verification tools.

- **Pace work against quota resets.** See provider readings, reset times, and freshness, then apply configured dispatch limits. Missing or stale readings show as unknown.
- **Understand token and cache costs.** Compare uncached input, cache reads and writes, and output where telemetry is available. Use cost estimates to decide whether to reuse context or start fresh.
- **Tie quality gates to the change.** Configured gates require test and review evidence for the commit being evaluated. Missing or stale evidence blocks approval. The live desktop topology shows how provider readings feed pacing and links watcher health to its data source.

## Why teams adopt it

The watcher, history, and coordination run locally without an Orbis cloud account. Local service endpoints bind to loopback, and remote access is opt-in. License verification uses Ed25519 offline. With enforcement enabled, an expired license reports an open-ended read-only fallback that preserves access to local data.

Teams can use Claude, Codex, Gemini, and local OpenAI-compatible models in the same setup. Meter coverage and dispatch eligibility vary by provider and harness. Local endpoints are governed by compute policy.

## Five-minute evaluation checklist

1. **Scope.** Identify which core and opt-in components you need. [README](../README.md#how-the-pieces-fit)
2. **Setup.** Check prerequisites. On an installed evaluation machine, run the documented health check and confirm meter freshness. [Setup](SETUP.md)
3. **Architecture.** Trace provider readings through pacing and the watcher. Check the daemon's local API boundary. [System overview](../README.md#how-the-pieces-fit) · [Daemon architecture](../rust/crates/fw-daemon/README.md)
4. **Licensing.** Check the terms and confirm the verifier's behavior for a valid, expired, or tampered license. [License terms](../LICENSE) · [Offline verification](../rust/crates/fw-cli/src/license.rs)
5. **Harness fit.** Check your provider routes, available meters, and dispatch hold behavior before enabling automation. [Provider configuration](PROVIDERS_SCHEMA.md) · [Dispatch gate](DISPATCH_GATE.md)
