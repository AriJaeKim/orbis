# Provider Capability Probe Template (Schema v1)

Fleet Watch queries any provider — cloud CLI/API, local LLM server, Colab GPU runtime, or custom BYOK endpoint — using a versioned capability probe template defined in [`rust/crates/fw-core/src/provider_capabilities.rs`](../rust/crates/fw-core/src/provider_capabilities.rs).

Callers obtain the prompt instructions and JSON skeleton from `default_capability_probe_template()` and validate every returned JSON payload with `validate_capability_probe_response(raw_json)`.

## Safety & Validation Guarantees

- **Strict size and nesting bounds**: responses exceeding `MAX_CAPABILITY_PROBE_BYTES` (`65536` bytes) or nesting depth `16` are rejected before deserialization.
- **No unknown or duplicate fields**: parsed with `parse_strict` (duplicate-key rejection) and `#[serde(deny_unknown_fields)]` on every report struct.
- **Secret refusal**: any forbidden credential key (`api_key`, `token`, `authorization`, `headers`, etc.), raw token shape, URL userinfo (`https://user:pass@...`), or auth header in `rate_limit_headers` is rejected via `fw_core::secrets`.
- **Honest defaults**: unproven capabilities must stay `false` (or `null`), and dependent flags are cross-checked (for example, `supports_parallel_tools` requires `supports_tools = true`, and `effort_levels`/`thinking_budget_tokens` require `supports_thinking = true`).

## JSON Schema (`schema_version = 1`)

```json
{
  "schema_version": 1,
  "provider": {
    "provider_id": "example-provider",
    "display_name": "Example Provider",
    "tier": "cloud | local | colab | custom",
    "auth_kind": "subscription | api_key | oauth | local | none | custom",
    "billing_tier": "payg"
  },
  "models": [
    {
      "model_id": "example-model-v1",
      "aliases": ["example-default"],
      "family": "example",
      "context_window_tokens": 128000,
      "max_output_tokens": 8192,
      "supports_system_prompt": true
    }
  ],
  "reasoning": {
    "supports_thinking": false,
    "effort_levels": [],
    "default_thinking_enabled": false,
    "thinking_budget_tokens": null
  },
  "tooling": {
    "supports_tools": false,
    "supports_parallel_tools": false,
    "supports_mcp": false,
    "supports_json_schema": false,
    "supports_streaming_sse": true
  },
  "multimodal": {
    "vision": false,
    "audio_in": false,
    "audio_out": false,
    "video": false,
    "pdf": false,
    "max_attachment_bytes": null
  },
  "concurrency": {
    "max_concurrent_tasks": 1,
    "supports_queueing": false,
    "rate_limit_headers": []
  },
  "health": {
    "health_endpoint": "/health",
    "typical_ttft_ms": null,
    "probe_timeout_ms": 10000
  }
}
```

## Usage by Provider Tier

### 1. Cloud CLI / Subscription API (`tier: "cloud"`)

- Set `auth_kind` to `"subscription"`, `"oauth"`, or `"api_key"`, and populate `billing_tier` (e.g. `"pro"`, `"max"`, `"payg"`).
- List all exposed models and aliases in `models` with accurate `context_window_tokens` and `max_output_tokens`.
- Populate `reasoning.effort_levels` and `thinking_budget_tokens` when `supports_thinking` is `true`.
- Set `concurrency.max_concurrent_tasks` to the provider's safe parallel work-slot limit (`> 1` when concurrent sessions are supported) and list rate-limit header names (e.g. `"retry-after"`, `"x-ratelimit-reset-requests"`) in `concurrency.rate_limit_headers`.

### 2. Local LLM Server (`tier: "local"`)

- Set `auth_kind: "local"` and `billing_tier: "unmetered"`.
- Set `concurrency.max_concurrent_tasks: 1` (unless the local server explicitly supports batched parallel slots) so Fleet Watch does not oversubscribe local VRAM.
- Point `health.health_endpoint` at the local health/models path (for example `http://127.0.0.1:11434/api/tags` or `/health`).

### 3. Colab GPU Runtime (`tier: "colab"`)

- Set `auth_kind: "none"` (or `"custom"` for gateway-authenticated tunnels) and `concurrency.max_concurrent_tasks: 1`.
- Set `health.health_endpoint` to a relative path such as `"/health"` and increase `health.probe_timeout_ms` (e.g. `15000`) to account for cold starts.

### 4. Custom BYOK Endpoint (`tier: "custom"`)

- Set `auth_kind: "api_key"` (never embed the key itself in the probe response) and `billing_tier` to your plan label or `null`.
- Declare only verified `tooling` and `multimodal` flags so Fleet Watch degrades gracefully when an endpoint lacks parallel tools, MCP, or vision support.

## Rust Entry Points

```rust
use fw_core::provider_capabilities::{
    default_capability_probe_template, validate_capability_probe_response,
};

let template = default_capability_probe_template();
let raw_json = serde_json::to_string(&template.response_template)?;
let report = validate_capability_probe_response(&raw_json)?;
let summary_caps = report.to_provider_capabilities();
```
