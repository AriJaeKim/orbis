### Typed v1 payloads

The core request and response types live in `rust/crates/fw-contract/src/`. The OpenAPI 3.1
generator builds component schemas and operation references together with `schemars`.
Regenerate from the repository root in this order.

```sh
cargo run --locked --manifest-path rust/Cargo.toml -p fw-contract --example openapi
python -I -X utf8 tools/generate_v1_clients.py
```

The second command reads `docs/openapi.v1.json` and writes the web route table and both
clients’ `src/generated/v1-client.ts` and `src/generated/v1-contract.ts`. Use `V1Requests` and
`V1Responses` by operation name. Callers still validate incoming data at runtime.

`POST /v1/peers/reconcile` aliases `POST /v1/peers?scope=reconcile` before preflight.
Sign the actual request target. Both use the legacy reply signature target and require a
verified link, explicit service sharing and a shared project. Binary range probes compare
SHA-256 fingerprints. Per-key winners for signed JUnit receipts and mutation canaries
stay in the metadata replica and never change local policy.
