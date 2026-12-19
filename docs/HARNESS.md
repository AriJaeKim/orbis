# Native OpenAI-Compatible HTTP Harness (Burn Track) — Quickstart

A standalone, dependency-free chat-completions client inside `fw-daemon`
(`rust/crates/fw-daemon/src/native_harness.rs`, module `fw_daemon::native_harness`).
It talks directly to OpenAI-compatible servers: no wrapper CLIs, no consumer-OAuth
scraping, no new crate dependencies, `#![forbid(unsafe_code)]`.

> **Status note.** The harness is a Rust library API. As of this doc it ships **no
> HTTP route of its own**: there is no `/v1/harness/prompt` endpoint in the code.
> If a daemon route is added later, document its request/response schema here
> in the same PR. Until then, the contract below is the library contract
> (`NativeChatRequest` -> `NativeChatResponse`).

## Targets

`NativeProviderTarget` is a serde-tagged enum (`"kind"`, snake_case):

| `kind` | Fields | Network rule |
| --- | --- | --- |
| `bonsai_local` | `base_url`, `model` | loopback only |
| `ollama_local` | `base_url`, `model` | loopback only |
| `open_ai_api_key` | `base_url`, `model`, `api_key_env` | public `https://` BYOK |
| `gemini_vertex_byok` | `base_url`, `model`, `api_key_env` | public `https://` BYOK |

Defaults: Bonsai `http://127.0.0.1:8080` with model `bonsai-2.5-27b`; Ollama
`http://127.0.0.1:11434`. `NativeProviderTarget::default()` is the Bonsai target.

```json
{ "kind": "bonsai_local", "base_url": "http://127.0.0.1:8080", "model": "bonsai-2.5-27b" }
```
```json
{ "kind": "open_ai_api_key", "base_url": "https://api.openai.com/v1",
  "model": "<model-id>", "api_key_env": "OPENAI_API_KEY" }
```

`base_url` path handling: an empty path becomes `/v1/chat/completions`; a path that
already ends in `/chat/completions` is kept; otherwise `/chat/completions` is appended.
Paths with `\`, `.`/`..` segments, encoded separators/traversal, or bad percent-encoding
are rejected. URL credentials (`user:pass@host`) are rejected.

## Endpoint rules

**Local (Bonsai/Ollama)** — host must be `127.0.0.1`, `localhost`, or `[::1]`.
Cleartext `http://` is allowed *only* here. `LoopbackHttpTransport` (the built-in
transport) speaks HTTP/1.1 over `std::net::TcpStream` and does **not** do TLS, so it
rejects `https://` endpoints.

**Cloud BYOK** (`open_ai_api_key`, `gemini_vertex_byok`):
- `https://` only, no URL credentials.
- Loopback, private, link-local, ULA, documentation, NAT64, 6to4 and other
  non-public hosts/IPs are rejected unconditionally, even if allow-listed.
  Single-label hosts and `.local`, `.localhost`, `.internal`, `.localdomain`,
  `.home.arpa` names are rejected.
- Origins are bound to an allowlist. With no `allowed_origins`, only the official
  hosts are accepted: `api.openai.com` (OpenAI) and
  `generativelanguage.googleapis.com` or `<region>-aiplatform.googleapis.com`
  (Gemini/Vertex), all on port 443.
- To use another OpenAI-compatible host (OpenRouter, a gateway), the operator passes
  explicit origins, each a public `https://` origin, e.g.
  `runner.with_allowed_origins(["https://llm-gateway.example"])`.
- For the exact allow-listed origin `https://openrouter.ai`, a finite non-negative
  numeric `usage.cost` is exposed as `openrouter_account_charge_usd`. Zero is a
  measured zero; absent or invalid values remain unknown. This account charge is
  separate from `provider_reported_cost_usd` and rate-card `estimated_cost_usd`.
  Other OpenAI-compatible origins ignore `usage.cost` and retain generic attribution.
- The runner refuses a BYOK transport unless it certifies
  `forbids_cross_origin_redirects()` and (for non-loopback endpoints)
  `validates_resolved_peer_addresses()` — i.e. every resolved peer IP must pass
  `is_globally_reachable_ip`. Cloud calls need a custom `ChatTransport` that
  provides TLS; the bundled loopback transport is for local servers.

**Model policy.** The native harness checks the shared denylist and validates model IDs.
Gemini 4 Carbon (`gemini-4-carbon`) supports `low`, `medium` and `high` for
`thought_level`. It defaults to `high` and clamps `xhigh` to `high`.

## Secrets (BYOK)

Config stores only an **env-var name** (`api_key_env`, must match
`[A-Z][A-Z0-9_]{1,127}`); a pasted raw key there is rejected. The key is resolved at call
time through a `SecretProvider` (`EnvSecretProvider` by default, `MapSecretProvider`
for tests/injection). A missing or empty value yields
`MissingSecret { env_var }`. The key is sent only as an `Authorization: Bearer` header.

## Running a request

```rust
use fw_daemon::native_harness::*;

let runner = NativeHarnessRunner::loopback_default();
let req = NativeChatRequest::new(
    NativeProviderTarget::bonsai_local_default(),
    vec![ChatMessage::system("Be terse."), ChatMessage::user("ping")],
)
.with_temperature(0.2)
.with_max_tokens(256);
let resp = runner.complete(&req)?; // content, model, finish_reason, usage
```

Request contract (`NativeChatRequest`):
- `messages`: non-empty; roles `system|user|assistant`; no NUL bytes; combined
  content <= 1 MiB.
- `temperature` (optional): finite, `0.0..=2.0`. `max_tokens` (optional): >= 1.
- The wire body is an OpenAI chat-completions JSON with `stream: false`
  (no streaming).

Response contract (`NativeChatResponse`): `model`, `content`, `finish_reason`,
and `usage` (`prompt_tokens`, `completion_tokens`, `total_tokens`, each optional;
total is derived when the server omits it but sends the parts).

## Limits and timeouts

| Limit | Value |
| --- | --- |
| Response body | 2 MiB, fail-closed (`ResponseTooLarge`) |
| Response headers | 32 KiB, 128 headers |
| Connect / write / read timeout | 5 s / 10 s / 60 s |
| Whole-request deadline (default) | 75 s (`with_request_timeout` to change) |

Chunked responses have bounded chunk-size lines, trailers and framing overhead;
ambiguous framing is rejected (`ProtocolError`). A non-200 status becomes
`HttpStatus { status, message }`; malformed 200 bodies become `InvalidResponse`.

## Redaction guarantees

- `SecretValue` never serializes and prints as `[REDACTED]` in `Debug`/`Display`.
- `Debug` of targets prints only the kind and field *lengths*; `ChatMessage` and
  request/response `Debug` omit message content (prompts can hold pasted secrets);
  `MapSecretProvider` prints env-var names only.
- Every error path runs through `sanitize_error_text`: it scrubs the active key,
  `Bearer`/`Basic`-style inline auth, and raw-secret patterns, strips control
  characters and caps snippets at 512 bytes. A custom `SecretProvider`'s error text is
  never propagated.
- Provider error bodies are reduced to a safe summary (status plus a sanitized
  error code) before being surfaced.

## Bonsai local server quickstart

1. Start a `llama-server` (or Ollama / LM Studio) bound to loopback, listening on the
   target port (default 8080), serving the model id you configure.
2. Use `bonsai_local` with `http://127.0.0.1:8080` (or your port) and that model id.
3. Call `runner.complete(..)`. Nothing leaves the machine; no key is needed.

Troubleshooting: `InvalidConfig` mentioning loopback means the host isn't
`127.0.0.1`/`localhost`/`[::1]`; `TransportIo` usually means nothing is listening.

## Tests

`cargo test -p fw-daemon --lib native_harness` covers loopback round-trips, chunked
and oversized responses, redaction, endpoint-policy rejections, and BYOK via a fake
transport. Privacy gate: `python -I -X utf8 -m unittest discover -s tests -p test_oss_privacy_guard.py`.
