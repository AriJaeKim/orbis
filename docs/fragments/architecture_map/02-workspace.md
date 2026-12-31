## Rust Workspace Crates & Binaries

Paths are relative to each `rust/crates/<crate>/src/`.

| Crate | Targets | Entry points |
| --- | --- | --- |
| fw-auth | `lib fw_auth` | `lib.rs` |
| fw-cli | `lib fw_cli`, `bin fleet-watch` | `lib.rs`, `main.rs` |
| fw-contract | `lib fw_contract` | `lib.rs` |
| fw-core | `lib fw_core` | `lib.rs` |
| fw-daemon | `lib fw_daemon`, `bin fw-daemon`, `bin fw-golden`, `bin fw-golden-worker` | `lib.rs`, `main.rs`, `bin/fw-golden-worker.rs`, `bin/fw-golden.rs` |
| fw-hooks | `lib fw_hooks`, `bin fw-hook-shim` | `lib.rs`, `main.rs` |
| fw-http-proto | `lib fw_http_proto` | `lib.rs` |
| fw-mcp | `lib fw_mcp`, `bin fw-mcp` | `lib.rs`, `main.rs` |
| fw-meters | `lib fw_meters` | `lib.rs` |
| fw-ml-onnx | `lib fw_ml_onnx` | `lib.rs` |
| fw-workspace-hack | `lib fw_workspace_hack` | `lib.rs` |
