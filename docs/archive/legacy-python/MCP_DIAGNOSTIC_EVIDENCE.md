# MCP diagnostic: controlled Linux and Windows evidence

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/MCP_DIAGNOSTIC_EVIDENCE.md)

> **Status (Rust migration):** `tools/measure_mcp_diagnostic.py` was retired in Wave 3 (`#1483`) and the legacy Python MCP diagnostic helper ([mcp_diagnostic.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/MCP_DIAGNOSTIC_EVIDENCE.md#L3)) has been superseded by native Rust `fw-mcp` and `tools/rust_cutover_bench.py`. The dated measurements below are retained as historical evidence.

For v0.1.0, see [native setup](../../SETUP.md) and the [runtime architecture](../../ARCHITECTURE.md).
