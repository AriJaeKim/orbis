## Test Suites & CI Verification Gates

| Scope | Discovery or command |
| --- | --- |
| Rust workspace | `cargo test --manifest-path rust/Cargo.toml --workspace --locked` |
| Web | Files matching `tests/*.test.*` |
| Android web settings | `tests/fw_android/phone_settings.test.js` (discovered separately from Web) |
| Live daemon E2E | `tests/test_live_daemon_regression.py` starts a built `fw-daemon` on a loopback port with a temporary state directory and checks the HTTP and dashboard contract, including the rich media cases in `tests/rich_media_security_matrix.py` |
| Desktop | Files matching `desktop/src/**/*.test.*` |
| OSS metadata and privacy | Files matching `tests/test_oss_*.py` |
| CORE | `python -I -B -X utf8 tools/verify.py --suite core` on the proposed commit |

See `.github/workflows/ci.yml` for the PR matrix. Focused map checks cover only this reference.
