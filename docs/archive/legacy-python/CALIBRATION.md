# Fixture-only interval calibration

> Historical implementation notes. For the native binaries and current setup, see [Fleet Watch setup](../../SETUP.md). [Original revision](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/CALIBRATION.md)

> **Status (Rust migration):** [usage_calibration.py](https://github.com/AriJaeKim/fleet-watch/blob/2d912c3ec4431f14ca79763aa7bc0ef02618ab86/docs/CALIBRATION.md#L3) (`usage_calibration.calibrate_interval`) was retired in Wave 3 (`#1483`) as an unwired fixture-only prototype. Live meter accounting is handled by native Rust `fw-meters` and `fw-daemon`. This document is retained as the historical interval-calibration contract.

For v0.1.0, see [native setup](../../SETUP.md) and the [runtime architecture](../../ARCHITECTURE.md).
