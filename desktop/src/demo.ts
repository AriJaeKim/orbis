// Demo data for the browser preview and the offline fallback. Clearly marked demo; never mixed with live values.

import { buildPacingView } from "./providersPacing";
import type { DashboardSnapshot, LicenseStatus, ProviderConfig, ProviderRegistryEnvelopeV1, ProvidersPacingView } from "./types";

const HOUR_MS = 3_600_000;

export function demoSnapshot(nowMs: number = Date.now()): DashboardSnapshot {
  return {
    schema: 1,
    demo: true,
    now: new Date(nowMs).toISOString(),
    watcher: "running",
    health: "running",
    snapshot_age_s: 18,
    snapshot_text: "Demo data",
    advice: "Demo: on pace for the week.",
    level: "OK",
    pace_line: null,
    session_window: "09:00-14:00",
    reset: "Fri 13:00",
    error: null,
    weekly_pct: 38,
    weekly_elapsed_pct: 41,
    weekly_left_m: 81.2,
    session_pct: 27,
    session_left_m: 9.6,
    session_budget_m: 13.1,
    meters: [
      { name: "Claude", source: "claude", five_hour: 27, week: 38, resets_at: new Date(nowMs + 2.4 * HOUR_MS).toISOString(),
        as_of: null, live: true, note: null },
      { name: "Codex", source: "codex", five_hour: 12, week: 55, resets_at: new Date(nowMs + 4.1 * HOUR_MS).toISOString(),
        as_of: null, live: true, note: null },
    ],
  };
}

export const DEMO_SNAPSHOT = demoSnapshot(Date.parse("2026-12-04T17:00:00Z"));

export const DEMO_PROVIDERS: ProviderConfig = {
  config_found: false,
  meters: ["claude", "codex"],
  providers: [
    { id: "anthropic", name: "Anthropic", meter_source: "claude", metered: true, auth_mode: "subscription",
      key_env_names: [], burn_policy: "task_aligned" },
    { id: "openai", name: "OpenAI", meter_source: "codex", metered: true, auth_mode: "api_key_env",
      key_env_names: ["OPENAI_API_KEY"], burn_policy: "highest" },
    { id: "gemini", name: "Google Gemini", meter_source: null, metered: false, auth_mode: "subscription",
      key_env_names: [], burn_policy: "task_aligned" },
  ],
};

export const DEMO_LICENSE: LicenseStatus = { enforced: false, mode: "unrestricted", reason: "enforcement_disabled" };

/// The live meter each known provider id feeds (Rust `KNOWN_PROVIDERS`), for the demo's usage-vs-cap readouts.
const DEMO_METER_FOR: Partial<Record<string, string>> = { anthropic: "claude", openai: "codex" };

/// docs/PROVIDERS_SCHEMA.md's example registry, normalized: env NAMES and presence flags only, never values.
export const DEMO_REGISTRY: ProviderRegistryEnvelopeV1 = {
  schema_version: 1,
  ok: true,
  source: "demo",
  errors: [],
  providers: {
    anthropic: {
      id: "anthropic", schema_version: 1, enabled: true, display_name: "Anthropic Subscription",
      auth_mode: "subscription", protocol: "anthropic", base_url: null, api_key_env: null, api_key_present: false,
      unmetered: false, models: ["claude-opus-4-6", "claude-sonnet-4-6", "claude-haiku-4-5"], burn_mode: false,
      burn_model_policy: "task_aligned", caps: { weekly_pct: 99, five_hour_pct: 95, monthly_usd: null },
    },
    "local-lm": {
      id: "local-lm", schema_version: 1, enabled: true, display_name: "Local Server", auth_mode: "local",
      protocol: "openai", base_url: "http://127.0.0.1:8443/v1", api_key_env: null, api_key_present: false,
      unmetered: true, models: ["local-coder-27b"], burn_mode: false, burn_model_policy: "task_aligned",
      caps: { weekly_pct: null, five_hour_pct: null, monthly_usd: null },
    },
    minimax: {
      id: "minimax", schema_version: 1, enabled: true, display_name: "MiniMax", auth_mode: "api_key",
      protocol: "anthropic", base_url: null, api_key_env: "MINIMAX_API_KEY",
      api_key_present: false, unmetered: false, models: ["MiniMax-M1"], burn_mode: false,
      burn_model_policy: "task_aligned", caps: { weekly_pct: null, five_hour_pct: null, monthly_usd: 50 },
    },
    openrouter: {
      id: "openrouter", schema_version: 1, enabled: true, display_name: "OpenRouter", auth_mode: "api_key",
      protocol: "openai", base_url: null, api_key_env: "OPENROUTER_API_KEY",
      api_key_present: true, unmetered: false, models: ["anthropic/claude-sonnet-4", "openai/gpt-5-mini"],
      burn_mode: true, burn_model_policy: "higher_effort", caps: { weekly_pct: null, five_hour_pct: null, monthly_usd: 150 },
    },
  },
};

export const DEMO_PROVIDERS_PACING: ProvidersPacingView = buildPacingView(
  DEMO_REGISTRY, {}, (id) => DEMO_METER_FOR[id] ?? null,
);
