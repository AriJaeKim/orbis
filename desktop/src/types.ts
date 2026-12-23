// The typed values the Rust commands return (src-tauri/src/contract.rs). Unknown is null, never 0.

export type WatcherState = "running" | "not_running" | "unknown";
export type Health = "running" | "degraded" | "stale" | "unknown";

export interface MeterRow {
  name: string;
  source: string;
  five_hour: number | null;
  week: number | null;
  resets_at: string | null;
  as_of: string | null;
  live: boolean;
  note: string | null;
}

export interface DashboardSnapshot {
  schema: number;
  demo: boolean;
  now: string | null;
  watcher: WatcherState;
  health: Health;
  snapshot_age_s: number | null;
  snapshot_text: string | null;
  advice: string | null;
  level: string | null;
  pace_line: string | null;
  session_window: string | null;
  reset: string | null;
  error: string | null;
  weekly_pct: number | null;
  weekly_elapsed_pct: number | null;
  weekly_left_m: number | null;
  session_pct: number | null;
  session_left_m: number | null;
  session_budget_m: number | null;
  meters: MeterRow[];
}

export type AuthMode = "subscription" | "api_key_env" | "local";
export type BurnPolicy = "task_aligned" | "higher_effort" | "highest";

export interface ProviderEntry {
  id: string;
  name: string;
  meter_source: string | null;
  metered: boolean;
  auth_mode: AuthMode;
  key_env_names: string[];
  burn_policy: BurnPolicy;
}

export interface ProviderConfig {
  providers: ProviderEntry[];
  meters: string[];
  config_found: boolean;
}

export type LicenseMode = "unrestricted" | "licensed" | "read_only_grace" | "unknown";

export interface LicenseStatus {
  enforced: boolean;
  mode: LicenseMode;
  reason: string;
}

export interface DiagnosticsExport {
  file_name: string;
  folder_label: string;
  included_count: number;
  skipped_count: number;
  missing_count: number;
  zip_bytes: number;
}

export interface ShellError {
  code: string;
  message: string;
}

// ------------------------------------------------------------------------------------------------------------
// Provider registry schema v1 (docs/PROVIDERS_SCHEMA.md): the normalized, redacted envelope. Key values never
// cross IPC; only `api_key_env` names and an `api_key_present` flag.

export const PROVIDERS_SCHEMA_VERSION = 1;

export type RegistryAuthMode = "subscription" | "api_key" | "local";
export type RegistryProtocol = "anthropic" | "openai" | "gemini" | "cli" | "custom";
/// Same three values as the legacy BurnPolicy.
export type BurnModelPolicy = BurnPolicy;

export interface ProviderCapsV1 {
  weekly_pct: number | null;
  five_hour_pct: number | null;
  monthly_usd: number | null;
}

export interface NormalizedProviderV1 {
  id: string;
  schema_version: number;
  enabled: boolean;
  display_name: string | null;
  auth_mode: RegistryAuthMode;
  protocol: RegistryProtocol;
  base_url: string | null;
  api_key_env: string | null;
  api_key_present: boolean;
  unmetered: boolean;
  models: string[];
  burn_mode: boolean;
  burn_model_policy: BurnModelPolicy;
  caps: ProviderCapsV1;
}

export interface ValidationErrorV1 {
  code: string;
  path: string;
  message: string;
}

export interface ProviderRegistryEnvelopeV1 {
  schema_version: number;
  ok: boolean;
  source: string | null;
  providers: Record<string, NormalizedProviderV1>;
  errors: ValidationErrorV1[];
}

/// normal: follow even pace · catch_up: spend faster to get back to pace · burn: bypass over-pace holds (hard cap
/// still applies) · hold: start no new work.
export type { PacingMode } from "./generated/pacing-modes";
import type { PacingMode } from "./generated/pacing-modes";

export interface ProviderPacing {
  provider_id: string;
  configured_mode: PacingMode;
  mode: PacingMode;
  session_override: boolean;
  meter_source: string | null;
  unmetered: boolean;
}

/// `get_providers_pacing` / `set_provider_pacing_mode`.
export interface ProvidersPacingView {
  registry: ProviderRegistryEnvelopeV1;
  pacing: ProviderPacing[];
  overrides_persisted: boolean;
  /** False when the daemon's effective modes could not be read and `mode` is config.json alone (unverified). */
  effective_verified?: boolean;
  persisted_modes?: Record<string, PacingMode>;
}
