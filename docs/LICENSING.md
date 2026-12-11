# Orbis licensing FAQ

## What happens when updates expire?

License enforcement (`license.enforce`) is off by default, so Orbis runs in `unrestricted` mode. When enforcement is enabled, an expired license switches Orbis to `read_only_grace`, which preserves access to local data and observability.

When optional signed entitlements are used, the intended terms are perpetual fallback for the installed version and no recurring SaaS fees for local use.

## Does license verification require internet access?

No. Orbis verifies the signed JSON license locally using a trusted Ed25519 public key. Verification needs the license file, the public key, and the current time. It makes no network request. The license public key must be distinct from the update signing key. Reusing the update signing key returns the reason `license_key_is_update_key`.

The signature covers every top-level field except `signature`, including any extra fields. The verifier uses canonical JSON with sorted keys, no extra whitespace, and UTF-8 encoding without ASCII escaping.

## What’s in the license file?

The table shows the minted UTC expiry format with a trailing `Z`, which the Rust verifier requires. The Python checker also accepts ISO 8601 timestamps with explicit UTC offsets.

| Field | Schema 1 value |
| --- | --- |
| `schema` | JSON integer `1` |
| `customer` | Non-blank string identifying the customer |
| `edition` | Non-blank string naming the licensed edition |
| `seats` | Positive JSON integer that fits in an unsigned 64-bit integer |
| `expiry` | Update entitlement deadline in UTC, formatted `YYYY-MM-DDTHH:MM:SSZ` |
| `signature` | 64-byte Ed25519 signature encoded as hexadecimal |

The Rust verifier reports `Valid` for an authentic license before its deadline, `Expired` for an authentic license at or after that instant, and `Invalid` when validation fails. [Verifier source](../rust/crates/fw-core/src/license.rs)

## Where are the legal terms?

Orbis is open-source software licensed under the MIT License. See the [repository license](../LICENSE) and [third-party notices](../NOTICE).
