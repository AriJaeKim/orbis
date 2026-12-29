# Provider Registry Schema (`schema_version: 1`)

Orbis supports a provider-agnostic registry in `config.json` under the top-level `"providers"` key.
It unifies three customer credential and metering patterns behind one strict, versioned, Tk-free JSON contract shared by the native CLI and desktop app:

1. **BYO-subscription (`subscription`)** — CLI, OAuth, or account-level quota meters (for example Claude, Codex, or Gemini CLI).
2. **BYOK (`api_key`)** — Customer-supplied API keys referenced strictly by environment variable name (`api_key_env`). Raw keys are **never** stored in `config.json`.
3. **Local endpoints (`local`)** — Local OpenAI- or Anthropic-compatible servers on loopback (`http://127.0.0.1:...`, `http://localhost:...`, or `http://[::1]:...`), marked unmetered / local-compute gated.

## Backwards Compatibility

- Omitting `"providers"` (or setting `"providers": null` or `"providers": {}`) is valid and preserves all existing `config.json` behavior.
- If a provider entry omits `"burn_mode"`, the registry inherits a literal boolean from the legacy top-level `"burn_mode": { "<id>": true|false }` map when present, otherwise defaults to `false`. An explicit boolean `"burn_mode"` inside the provider entry always takes precedence.

## Input Contract (`config.json`)

Optional top-level version pin: `"providers_schema_version": 1` (defaults to `1` when omitted).
Each entry under `"providers": { "<id>": { ... } }` also accepts an optional `"schema_version": 1`. Any version other than integer `1` fails closed.

### Provider Fields

| Field | Required | Type | Default | Rules |
|---|---|---|---|---|
| `<id>` (map key) | Yes | `string` | — | Lowercase ASCII slug `^[a-z0-9][a-z0-9_-]{0,63}$`; `"schema_version"` is reserved. Max 64 providers. |
| `schema_version` | No | `integer` | `1` | Must be integer `1` (never boolean or string). |
| `enabled` | No | `boolean` | `true` | Strict JSON boolean. |
| `display_name` | No | `string \| null` | `null` | Single-line label, up to 80 chars, no control chars, no raw secrets. |
| `auth_mode` | Yes | `string` | — | `"subscription"` \| `"api_key"` \| `"local"`. |
| `protocol` | Yes | `string` | — | `"anthropic"` \| `"openai"` \| `"gemini"` \| `"cli"` \| `"custom"`. |
| `base_url` | For `local` | `string \| null` | `null` | Remote (`subscription`/`api_key`): `https://` only. Local (`local`): `http://` or `https://` on `127.0.0.1`, `localhost`, or `[::1]` only. No userinfo (`user:pass@`), query strings (`?...`), or fragments (`#...`). Trailing slash stripped on normalization. |
| `api_key_env` | For `api_key` | `string \| null` | `null` | Uppercase env var name `^[A-Z][A-Z0-9_]{1,127}$`. Disallowed for `subscription`; optional for `local`. Raw keys fail closed. |
| `models` | No | `string[]` | `[]` | Up to 64 unique model IDs, compared case-insensitively. For automatic worker routing an empty list uses the built-in catalog. A nonempty list limits selection to those IDs, independent of list order. |
| `burn_mode` | No | `boolean` | `false` (or legacy `burn_mode[id]`) | Strict boolean per-provider burn toggle. |
| `burn_model_policy` | No | `string` | `"task_aligned"` | `"task_aligned"` \| `"higher_effort"` \| `"highest"`. |
| `caps` | No | `object \| null` | `{all null}` | Optional `{ "weekly_pct": (0, 100], "five_hour_pct": (0, 100], "monthly_usd": [0, 1000000] }`. Non-finite numbers and unknown keys fail closed. |

### Automatic worker routing

The daemon checks each configured model against task tier, capability, ML isolation, burn mode, remaining quota and supported effort. Equal candidates sort by model ID, then provider ID. Ordinary routing keeps the best eligible model per provider. Ordered Pro and ML chains retain admitted siblings in order. Discovery can restrict the active models and lower their effort. Superseded IDs remain available as explicit pins when served.

Built-in models retain their tier and provider for automatic selection. An explicit provider and model pin can also use a model from another family when the provider offers it. Additional cloud IDs without tier metadata enter Standard and additional local IDs enter Light. IDs such as `vendor/model@v2` are valid. The pin menu compares IDs case-insensitively and preserves the provider's spelling. It omits ambiguous IDs and only lists tool-capable providers for prompt rules. Local models remain available for checked text delegates.

Retries keep the resolved task tier. If no eligible model remains in that tier, the task stops. Burn mode cannot promote a Light task to Sol, bypass a quota hold or override ML isolation. A saved Complex Sol pin remains valid when the provider offers Sol.

When a schedule specifies only a provider with a nonempty list, the daemon resolves an eligible model from that list before launch. If none is eligible, admission fails. Local text delegates check the selected endpoint's model. A scheduled Astra trigger requires Astra at the requested effort, including Low for a pre-stall retry. A retry uses the selected model's admitted effort unless the model also supports the saved thread preference.

### Fail-Closed Security Rules

- **No raw secrets in config:** Known secret-bearing fields (`api_key`, `secret`, `token`, `password`, `authorization`, `headers`, and camelCase/kebab-case variants) are rejected with `forbidden_secret_field`.
- **Embedded secret detection:** Values matching common key/token prefixes (`sk-...`, `sk-ant-...`, `AIza...`, `AKIA...`, `ghp_...`, `xox...`, `hf_...`, `gsk_...`, JWTs, PEM blocks, `Bearer ...`, or `KEY=VALUE` assignments) are rejected with `embedded_secret`.
- **Redacted diagnostics:** Validation errors and CLI outputs **never** echo raw secret values or environment variable values. Output exposes only `api_key_present: bool`.
- **All-or-nothing validation:** If any provider entry fails validation, `load_providers()` raises `ProviderConfigError` and `validate_providers()` returns `ok: false` with an empty `providers: {}` map.
- **Strict JSON file loading:** File reads are bounded, reject duplicate JSON keys, reject non-finite numbers (`NaN`/`Infinity`), and refuse symlinks, junctions, and Windows device paths.

## Example `config.json` Fragment

```json
{
  "providers_schema_version": 1,
  "providers": {
    "anthropic": {
      "schema_version": 1,
      "display_name": "Anthropic Subscription",
      "auth_mode": "subscription",
      "protocol": "anthropic",
      "models": ["claude-opus-4-6", "claude-sonnet-4-6", "claude-haiku-4-5"],
      "burn_mode": false,
      "burn_model_policy": "task_aligned",
      "caps": {
        "weekly_pct": 99.0,
        "five_hour_pct": 95.0
      }
    },
    "openrouter": {
      "schema_version": 1,
      "display_name": "OpenRouter",
      "auth_mode": "api_key",
      "protocol": "openai",
      "base_url": "https://openrouter.ai/api/v1",
      "api_key_env": "OPENROUTER_API_KEY",
      "models": ["anthropic/claude-sonnet-4", "openai/gpt-5-mini"],
      "burn_mode": true,
      "burn_model_policy": "higher_effort",
      "caps": {
        "monthly_usd": 150.0
      }
    },
    "minimax": {
      "schema_version": 1,
      "display_name": "MiniMax",
      "auth_mode": "api_key",
      "protocol": "anthropic",
      "base_url": "https://api.minimax.io/anthropic",
      "api_key_env": "MINIMAX_API_KEY",
      "models": ["MiniMax-M1"],
      "burn_mode": false,
      "burn_model_policy": "task_aligned",
      "caps": {
        "monthly_usd": 50.0
      }
    },
    "local-lm": {
      "schema_version": 1,
      "display_name": "Local Server",
      "auth_mode": "local",
      "protocol": "openai",
      "base_url": "http://127.0.0.1:8443/v1",
      "models": ["local-coder-27b"],
      "burn_mode": false,
      "burn_model_policy": "task_aligned"
    }
  }
}
```

## Normalized Redacted Output Envelope

`fleet-watch providers --json` emits a redacted JSON response:

```json
{
  "schema_version": 1,
  "ok": true,
  "providers": {
    "openrouter": {
      "id": "openrouter",
      "schema_version": 1,
      "enabled": true,
      "display_name": "OpenRouter",
      "auth_mode": "api_key",
      "protocol": "openai",
      "base_url": "https://openrouter.ai/api/v1",
      "api_key_env": "OPENROUTER_API_KEY",
      "api_key_present": true,
      "unmetered": false,
      "models": ["anthropic/claude-sonnet-4", "openai/gpt-5-mini"],
      "burn_mode": true,
      "burn_model_policy": "higher_effort",
      "caps": {
        "weekly_pct": null,
        "five_hour_pct": null,
        "monthly_usd": 150.0
      }
    }
  },
  "errors": []
}
```

## CLI usage

```powershell
fleet-watch providers --json
fleet-watch providers --config path/to/config.json --validate
fleet-watch providers --config path/to/config.json --provider openrouter --json
```

Exit codes: `0` = valid (and requested `--provider` found), `1` = validation/config error or missing `--provider`, `2` = CLI usage error.

## Rust / Tauri Consumer Contract

Native clients can deserialize the CLI `--json` output (or validate `config.json` directly with identical rules) using these `serde` types:

```rust
use std::collections::BTreeMap;
use serde::{Deserialize, Serialize};

pub const PROVIDERS_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    Subscription,
    ApiKey,
    Local,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    Anthropic,
    Openai,
    Gemini,
    Cli,
    Custom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BurnModelPolicy {
    TaskAligned,
    HigherEffort,
    Highest,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderCapsV1 {
    pub weekly_pct: Option<f64>,
    pub five_hour_pct: Option<f64>,
    pub monthly_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizedProviderV1 {
    pub id: String,
    pub schema_version: u32,
    pub enabled: bool,
    pub display_name: Option<String>,
    pub auth_mode: AuthMode,
    pub protocol: Protocol,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub api_key_present: bool,
    pub unmetered: bool,
    pub models: Vec<String>,
    pub burn_mode: bool,
    pub burn_model_policy: BurnModelPolicy,
    pub caps: ProviderCapsV1,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValidationErrorV1 {
    pub code: String,
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderRegistryEnvelopeV1 {
    pub schema_version: u32,
    pub ok: bool,
    pub source: Option<String>,
    pub providers: BTreeMap<String, NormalizedProviderV1>,
    pub errors: Vec<ValidationErrorV1>,
}
```

Contract rules for Rust/Tauri consumers:
- Check `schema_version == 1` before trusting any fields; fail closed on unknown future versions.
- Treat `ok == false` as an empty/blocked provider set and display `errors` without logging raw config text.
- Never serialize environment variable values across Tauri IPC; resolve `api_key_env` only inside the local runtime right before an outbound call.
