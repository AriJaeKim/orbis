# Special Thanks

Orbis stands on the shoulders of a huge amount of open-source software, open-weight models, and thoughtful developer tooling. This project would not exist without the maintainers, researchers, and communities behind the projects below.

For formal copyright and third-party notices bundled in release archives, see [NOTICE](NOTICE) and [LICENSE](LICENSE).

The global ESTOP follows [NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent) and [gastownhall/gastown](https://github.com/gastownhall/gastown) (MIT).

## Testers

Huge thank-you to everyone who tested, gave feedback, and helped shape Orbis:

- Hackcasual
- My Wife
- Phoebe
- Syamn
- Yangff
- M1ck
- Kiba
- Brian Bonnet
- Jalen Cope
- Ash
- Chris Dawson
- Brian Dawson
- Alan Barasch

## Rust Ecosystem

- **[serde](https://github.com/serde-rs/serde) & [serde_json](https://github.com/serde-rs/json)** — Fast, reliable serialization and JSON handling across the Rust CLI, daemon, hooks, meters, and MCP crates.
- **[chrono](https://github.com/chronotope/chrono) & [jiff](https://github.com/BurntSushi/jiff)** — Date, time, and system timezone handling for provider quota reset windows and pacing math.
- **[flate2](https://github.com/rust-lang/flate2-rs) & [miniz_oxide](https://github.com/Frommi/miniz_oxide)** — Pure-Rust deflate/gzip compression for release archive verification and backups.
- **[ed25519-dalek](https://github.com/dalek-cryptography/curve25519-dalek) & [sha2](https://github.com/RustCrypto/hashes)** — Ed25519 signature verification and SHA-256 hashing for signed updates and evidence receipts.
- **[regex](https://github.com/rust-lang/regex)** — Fast regular-expression matching for secret redaction and hook guards.
- **[html5gum](https://github.com/untitaker/html5gum)** — HTML tokenizer that turns feed post bodies into plain text.
- **[windows-sys](https://github.com/microsoft/windows-rs)** — Direct Windows API bindings for file locking, headless process management, and system diagnostics.

## Desktop & Web

- **[Tauri v2](https://github.com/tauri-apps/tauri)** (`tauri-apps/tauri`) — Lightweight native desktop shell wrapping the local Orbis web UI and daemon endpoints.
- **[React](https://github.com/facebook/react)** — Component model powering the desktop and phone-first web interface.
- **[Vite](https://github.com/vitejs/vite)** — Fast development server and production frontend bundler.
- **[TypeScript](https://github.com/microsoft/TypeScript)** — Static typing across the desktop and web UI.
- **[Vitest](https://github.com/vitest-dev/vitest)** — Fast unit and component testing for the frontend.

## Local AI & Embeddings

- **[llama.cpp](https://github.com/ggml-org/llama.cpp)** (`ggml-org/llama.cpp`) — Local GGUF inference and embedding server runtime that makes running models on your own hardware practical.
- **[JustVugg/colibri](https://github.com/JustVugg/colibri)** (Apache-2.0) — Serves local Qwen4 models with Vulkan.
- **[Qwen](https://github.com/QwenLM/Qwen)** — Open-weight models used in local agent, summarization, and assistant workflows.
- **[Unsloth](https://github.com/unslothai/unsloth)** — Accessible fine-tuning and GGUF quantization tooling for local model experimentation.
- **[BAAI/bge-small-en-v1.5](https://huggingface.co/BAAI/bge-small-en-v1.5)** — Compact, fast text embeddings powering local hybrid code, doc, and thread search.
- **[Ollama](https://github.com/ollama/ollama)** — Clean local model serving and runtime support.

## Guardrails & Token Efficiency

- **[Hermes Agent](https://github.com/NousResearch/hermes-agent)** (MIT, Nous Research) inspired H-03 command deobfuscation and Windows command guards.

- **[zackruce/antigravity-token-guard](https://github.com/zackruce/antigravity-token-guard)** (MIT) — Prompt-cache warming, rule editing, command-output limits, and surgical read guards. See [NOTICE](NOTICE) for the MIT permission notice.
- **[anthropics/claude-plugins-official](https://github.com/anthropics/claude-plugins-official)** (Apache-2.0) — The `security-guidance` plugin's dangerous-code patterns, adapted for the write security scan. See [NOTICE](NOTICE).

## Infrastructure & Design Inspiration

- **[Tailscale](https://tailscale.com/)** — Private mesh networking and HTTPS so you can check and steer your own machines from your phone without exposing ports to the public internet.
- **[SQLite FTS5](https://www.sqlite.org/fts5.html)** — Rock-solid embedded storage and full-text search for local docs, symbol indexes, and thread/channel history.
- **[Model Context Protocol (MCP)](https://modelcontextprotocol.io/)** — Open standard connecting Orbis's read-only usage and coordination tools to AI coding clients.
- **[Claude Code](https://docs.anthropic.com/en/docs/claude-code/overview)** — Coding agent, lifecycle hooks, and status-line patterns that helped inspire Orbis's pacing and safety tooling.
- **[OpenAI Codex CLI](https://github.com/openai/codex)** — Open-source terminal coding agent and workflow conventions.
- **[Gemini / Antigravity CLI](https://github.com/google-gemini/gemini-cli)** — Gemini agent CLI workflows and multi-provider orchestration support.
- **[pingdotgg/t3code](https://github.com/pingdotgg/t3code)** (MIT License, Copyright (c) 2026 T3 Tools Inc.) — Thread-centric multi-agent orchestration, runtime reliability, and telemetry patterns adapted into Orbis (see [NOTICE](NOTICE) for full MIT license text; upstream trademarks and visual assets are not used).

- **[earendil-works/pi](https://github.com/earendil-works/pi)** by Mario Zechner and Earendil Works (MIT, Copyright (c) 2026 Earendil Inc.) informed Orbis's prompt cache warming policy. See [NOTICE](NOTICE) for the MIT permission notice.
- **[NousResearch/hermes-agent](https://github.com/NousResearch/hermes-agent)** (MIT, Copyright (c) 2025 Nous Research) informed Orbis's repetition detection, tool schema sanitization (`tools/schema_sanitizer.py`), safe tool-argument coercion (`tools/arg_coercion.py`), monitor-mode schedules (`cron/monitor.py`), zero-tool schedule retries (`cron/unreachable_retry.py`), per-schedule notes (`cron/notepad.py`), fail-closed diagnostics redaction, exact-value streaming secret scrubbing, URL `sk-` slug filtering, preview URL safety checks (`tools/browser_url_policy.py`, `utils/url_safety.py`), bounded hook output spilling, process-tree stop order with a survivor check (`terminal_backends/process_registry_termination.py`), bounded event replay (`tui_gateway/event_replay.py`), open server-request re-delivery (`tui_gateway/server_requests.py`), prompt-cache divergence attribution (`agent/prompt_cache_lifecycle/divergence.py`), usage-anchored token accounting (`agent/usage_anchor.py`), unified skills guard (`tools/skills_guard.py`, `tools/skills_guard_credentials.py`), skill provenance ledger (`tools/skill_ledger.py`), shared threat-pattern table (`approval/threat_patterns.py`), and the designs of tiered slash-command ranking, typed-slot automation blueprints, the memory pressure banner, stale chunk reload recovery and the prompt budget breakdown. See [NOTICE](NOTICE) for the MIT permission notice. The adaptation excludes upstream credentials, the Google Cloud OAuth Client ID, Nous Portal endpoints, and upstream branding.
- **[azakhary/humanoit](https://github.com/azakhary/humanoit)** (MIT) — its companion pairing flow (`companion/pairing.mjs`) inspired Orbis's origin-bound browser pairing: short-lived grants, a local approval step, and remembered connections stored only as token digests. Reimplemented in Rust; no code was copied.

## X Posts, Write-Ups & Community Concepts

A lot of what shaped Orbis started as a single idea someone shared in public — a post on X, a technical write-up, or a pattern discussed across the AI engineering community. Thank you to everyone who builds and shares their work openly.

- **Hybrid Search & Reciprocal Rank Fusion (RRF)** — Combining SQLite FTS5 keyword matching with local vector embeddings so code and thread lookup stays fast and offline.
- **Context Lifecycle Hooks & Handoff Snapshots** — Community patterns for keeping long-running agent sessions bounded, clearable, and recoverable without losing state.
- **Fail-Closed Gates & Quota Pacing** — Treating unknown telemetry as unknown (never zero) and pacing work evenly across provider reset windows.

---

## Keep Adding to This List

Contributors and maintainers: whenever Orbis adopts a new crate, package, model, or tool — or builds on an X post, write-up, or concept shared by someone else — please append a short line in the matching section above (or add a new section) in the same PR.
