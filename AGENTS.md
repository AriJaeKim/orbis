# Installing Orbis

Follow [native setup](docs/SETUP.md) for a platform archive or a Rust build. Verify the artifact checksum before installation. Ask before changing client settings, enabling hooks or MCP, or configuring persistent startup. Use `fw-daemon --status --json` and `fleet-watch doctor --json` to report installation health.

For Orbis/Fleet Watch, prefer battle-tested, pinned MIT or Apache-2.0 open-source crates, libraries, and models over custom implementations of solved infrastructure such as tokenizers, ONNX/LLM runtimes, classifiers, and structured decoding.

For code changes, follow [CONTRIBUTING.md](CONTRIBUTING.md).
