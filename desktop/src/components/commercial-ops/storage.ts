// Pure helpers for Commercial Ops Slice 6:
// - BYOK key masking & secret-safe localStorage persistence (fw_desktop_byok_byosub_v1)
// - Health Probe readiness evaluation (READY / DEGRADED / STALE)
// - Verification of native support archive receipts

import {
  DEFAULT_BYO_SUB_ACCOUNTS,
  DEFAULT_BYOK_PROVIDERS,
  type BurnPolicy,
  type ByoSubAccountConfig,
  type ByokProviderConfig,
  type HealthProbeState,
  type PersistedByokByoSubConfig,
  type ProbeReadiness,
  type SupportBundleArtifact,
  type SupportBundleExportFailure,
  type SupportBundleExportResult,
} from "./types";

export const BYOK_BYOSUB_STORAGE_KEY = "fw_desktop_byok_byosub_v1";

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

const VALID_BURN_POLICIES: ReadonlySet<BurnPolicy> = new Set([
  "task_aligned",
  "higher_effort",
  "highest",
]);

/**
 * Produces a non-reversible masked key hint suitable for display and metadata persistence.
 * Never returns the raw key. For short inputs (< 8 chars), returns "****".
 */
export function maskApiKey(rawKey: string): string {
  const trimmed = rawKey.trim();
  if (!trimmed) return "";
  if (trimmed.length < 8) return "****";
  const last4 = trimmed.slice(-4);
  if (/^sk-/i.test(trimmed)) {
    return `sk-...${last4}`;
  }
  if (/^AIza/i.test(trimmed)) {
    return `AIza...${last4}`;
  }
  return `****...${last4}`;
}

/**
 * Detects whether a string appears to contain a raw unmasked secret/API key.
 * Used as a defense-in-depth guard before any persistence or export.
 */
export function containsRawSecret(text: string): boolean {
  if (!text) return false;
  return (
    /\bsk-(?:proj-|ant-|or-v1-)?[A-Za-z0-9_-]{12,}\b/.test(text) ||
    /\bAIza[0-9A-Za-z_-]{20,}\b/.test(text) ||
    /-----BEGIN [A-Z ]*PRIVATE KEY-----/.test(text)
  );
}

/**
 * Sanitizes a masked hint so a raw secret can never slip into storage even if passed directly.
 */
export function sanitizeMaskedHint(hint: string | null): string | null {
  if (!hint) return null;
  const trimmed = hint.trim();
  if (!trimmed) return null;
  return /^(?:\*{4}|(?:sk-|AIza|\*{4})\.\.\.[\w-]{4})$/.test(trimmed) ? trimmed : null;
}

export function clampPct(value: number, fallback: number): number {
  if (!Number.isFinite(value)) return fallback;
  return Math.max(1, Math.min(100, Math.round(value)));
}

export function sanitizeSpendCap(value: number | null): number | null {
  if (value === null || !Number.isFinite(value) || value < 0) return null;
  return Math.round(value * 100) / 100;
}

export function hasBaseUrlCredentialsOrQuery(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed) return false;
  if (trimmed.includes("?") || trimmed.includes("#") || containsRawSecret(trimmed)) {
    return true;
  }
  if (/^[a-z][a-z0-9+.-]*:\/\/[^/?#]*@/i.test(trimmed)) {
    return true;
  }
  try {
    const parsed = new URL(trimmed);
    if (parsed.username || parsed.password || parsed.search || parsed.hash) {
      return true;
    }
  } catch {
    // Non-URL strings are still checked for raw secrets, userinfo, query, and fragment above.
  }
  return false;
}

export function isValidBaseUrl(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed) return true;
  if (hasBaseUrlCredentialsOrQuery(trimmed)) return false;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === "https:") return true;
    if (
      parsed.protocol === "http:" &&
      (parsed.hostname === "localhost" || parsed.hostname === "127.0.0.1" || parsed.hostname === "[::1]")
    ) {
      return true;
    }
    return false;
  } catch {
    return false;
  }
}

export function getBrowserStorage(): StorageLike | null {
  try {
    if (typeof globalThis !== "undefined" && "localStorage" in globalThis && globalThis.localStorage) {
      return globalThis.localStorage;
    }
  } catch {
    return null;
  }
  return null;
}

/**
 * Serializes ONLY non-secret BYOK/BYO-Sub settings to localStorage under fw_desktop_byok_byosub_v1.
 * Raw API keys are strictly excluded and scrubbed.
 */
export function saveByokByoSubConfig(
  byok: ByokProviderConfig[],
  byoSub: ByoSubAccountConfig[],
  storage: StorageLike | null = getBrowserStorage(),
): PersistedByokByoSubConfig {
  const payload: PersistedByokByoSubConfig = {
    schemaVersion: 1,
    byok: byok.map((item) => ({
      id: item.id,
      keyConfigured: Boolean(item.keyConfigured),
      maskedKeyHint: item.keyConfigured ? sanitizeMaskedHint(item.maskedKeyHint) : null,
      baseUrl: isValidBaseUrl(item.baseUrl) ? item.baseUrl.trim() : "",
      dailySpendCapUsd: sanitizeSpendCap(item.dailySpendCapUsd),
      monthlySpendCapUsd: sanitizeSpendCap(item.monthlySpendCapUsd),
    })),
    byoSub: byoSub.map((item) => ({
      id: item.id,
      pacingEnabled: Boolean(item.pacingEnabled),
      burnPolicy: VALID_BURN_POLICIES.has(item.burnPolicy) ? item.burnPolicy : "task_aligned",
      fiveHourCapPct: clampPct(item.fiveHourCapPct, 85),
      sevenDayCapPct: clampPct(item.sevenDayCapPct, 90),
    })),
  };

  const serialized = JSON.stringify(payload);
  if (containsRawSecret(serialized)) {
    throw new Error("Refused to persist potential raw secret to localStorage.");
  }

  if (storage) {
    try {
      storage.setItem(BYOK_BYOSUB_STORAGE_KEY, serialized);
    } catch {
      // Ignore quota/private-mode storage write failures gracefully.
    }
  }
  return payload;
}

/**
 * Loads persisted non-secret config and merges with defaults.
 * Observed BYO-Sub usage always stays null (Unknown) until live telemetry populates it.
 */
export function loadByokByoSubConfig(
  storage: StorageLike | null = getBrowserStorage(),
  defaultByok: ByokProviderConfig[] = DEFAULT_BYOK_PROVIDERS,
  defaultByoSub: ByoSubAccountConfig[] = DEFAULT_BYO_SUB_ACCOUNTS,
): { byok: ByokProviderConfig[]; byoSub: ByoSubAccountConfig[] } {
  const cloneByok = defaultByok.map((p) => ({
    ...p,
    baseUrl: isValidBaseUrl(p.baseUrl) ? p.baseUrl : "",
    maskedKeyHint: p.keyConfigured ? sanitizeMaskedHint(p.maskedKeyHint) : null,
  }));
  const cloneByoSub = defaultByoSub.map((s) => ({ ...s }));

  if (!storage) {
    return { byok: cloneByok, byoSub: cloneByoSub };
  }

  let raw: string | null = null;
  try {
    raw = storage.getItem(BYOK_BYOSUB_STORAGE_KEY);
  } catch {
    return { byok: cloneByok, byoSub: cloneByoSub };
  }
  if (!raw) {
    return { byok: cloneByok, byoSub: cloneByoSub };
  }

  try {
    const parsed = JSON.parse(raw) as Partial<PersistedByokByoSubConfig>;
    if (parsed.schemaVersion !== 1) {
      return { byok: cloneByok, byoSub: cloneByoSub };
    }

    const byokMap = new Map(
      Array.isArray(parsed.byok) ? parsed.byok.map((entry) => [entry.id, entry]) : [],
    );
    const mergedByok = cloneByok.map((def) => {
      const saved = byokMap.get(def.id);
      if (!saved) return def;
      return {
        ...def,
        // Browser metadata cannot verify the state of the native keychain.
        baseUrl: typeof saved.baseUrl === "string" && isValidBaseUrl(saved.baseUrl) ? saved.baseUrl : def.baseUrl,
        dailySpendCapUsd:
          typeof saved.dailySpendCapUsd === "number"
            ? sanitizeSpendCap(saved.dailySpendCapUsd)
            : saved.dailySpendCapUsd === null
              ? null
              : def.dailySpendCapUsd,
        monthlySpendCapUsd:
          typeof saved.monthlySpendCapUsd === "number"
            ? sanitizeSpendCap(saved.monthlySpendCapUsd)
            : saved.monthlySpendCapUsd === null
              ? null
              : def.monthlySpendCapUsd,
      };
    });

    const byoSubMap = new Map(
      Array.isArray(parsed.byoSub) ? parsed.byoSub.map((entry) => [entry.id, entry]) : [],
    );
    const mergedByoSub = cloneByoSub.map((def) => {
      const saved = byoSubMap.get(def.id);
      if (!saved) return def;
      return {
        ...def,
        pacingEnabled: typeof saved.pacingEnabled === "boolean" ? saved.pacingEnabled : def.pacingEnabled,
        burnPolicy:
          saved.burnPolicy && VALID_BURN_POLICIES.has(saved.burnPolicy)
            ? saved.burnPolicy
            : def.burnPolicy,
        fiveHourCapPct:
          typeof saved.fiveHourCapPct === "number"
            ? clampPct(saved.fiveHourCapPct, def.fiveHourCapPct)
            : def.fiveHourCapPct,
        sevenDayCapPct:
          typeof saved.sevenDayCapPct === "number"
            ? clampPct(saved.sevenDayCapPct, def.sevenDayCapPct)
            : def.sevenDayCapPct,
      };
    });

    return { byok: mergedByok, byoSub: mergedByoSub };
  } catch {
    return { byok: cloneByok, byoSub: cloneByoSub };
  }
}

/**
 * Evaluates headless health probe readiness from snapshot age vs --max-snapshot-age and subsystem checks.
 */
export function evaluateHealthProbeReadiness(
  state: Pick<HealthProbeState, "snapshotAgeS" | "maxSnapshotAgeS" | "subsystems" | "ipcFailure">,
): ProbeReadiness {
  if (state.ipcFailure) {
    return "DEGRADED";
  }
  const maxAge = Math.max(1, Math.round(state.maxSnapshotAgeS));
  if (state.snapshotAgeS === null || !Number.isFinite(state.snapshotAgeS) || state.snapshotAgeS < 0 || state.snapshotAgeS > maxAge) {
    return state.snapshotAgeS === null ? "UNKNOWN" : "STALE";
  }
  if (state.subsystems.length === 0 || state.subsystems.some((s) => s.status === "unknown")) return "UNKNOWN";
  const hasFailOrWarn = state.subsystems.some(
    (s) => s.status === "fail" || s.status === "warn" || s.status === "blocked",
  );
  if (hasFailOrWarn) {
    return "DEGRADED";
  }
  return "READY";
}

export function isVerifiedSupportReceipt(
  result: SupportBundleExportResult | null,
  requested: readonly SupportBundleArtifact[],
): result is SupportBundleExportResult {
  if (!(result?.redacted === true && result.sha256Verified === true &&
    typeof result.sha256 === "string" && /^[a-f0-9]{64}$/i.test(result.sha256) &&
    typeof result.bundleName === "string" && /^[^.\\/][^\\/]*\.zip$/i.test(result.bundleName) &&
    typeof result.exportedAt === "string" && Number.isFinite(Date.parse(result.exportedAt)) &&
    Array.isArray(result.includedFiles) && result.includedFiles.length > 0 &&
    result.includedFiles.every((file) => typeof file === "string" && file.trim().length > 0) &&
    Number.isFinite(result.totalEstimatedKb) && result.totalEstimatedKb >= 0)) return false;

  const files = new Set(result.includedFiles);
  if (files.size !== result.includedFiles.length) return false;
  const selected = new Set(requested.filter((item) => item.included).map((item) => item.filename));
  if (result.includedFiles.some((file) => !selected.has(file))) return false;
  if (result.status === undefined && result.manifest === undefined) return true;
  if (!Array.isArray(result.manifest) || result.manifest.length !== requested.length) return false;

  const entries = new Map(result.manifest.map((entry) => [entry?.id, entry]));
  if (entries.size !== requested.length ||
      new Set(requested.map((item) => item.id)).size !== requested.length ||
      new Set(requested.map((item) => item.filename)).size !== requested.length) return false;
  let partial = false;
  for (const item of requested) {
    const entry = entries.get(item.id);
    if (entry?.filename !== item.filename) return false;
    if (!item.included) {
      if (entry.disposition !== "deselected" || files.has(item.filename)) return false;
    } else if (files.has(item.filename)) {
      if (entry.disposition !== "included") return false;
    } else {
      if (entry.disposition !== "unavailable" && entry.disposition !== "withheld_redaction") return false;
      partial = true;
    }
  }
  return result.status === (partial ? "partial" : "complete");
}

export async function requestSupportBundle(
  artifacts: SupportBundleArtifact[],
  exportBundle?: (artifacts: SupportBundleArtifact[]) =>
    Promise<SupportBundleExportResult | SupportBundleExportFailure> | SupportBundleExportResult | SupportBundleExportFailure,
): Promise<{ receipt: SupportBundleExportResult } | { error: string }> {
  if (!exportBundle) return { error: "Host backend required for redacted archive export." };
  try {
    const receipt = await exportBundle(artifacts);
    if (receipt && "error" in receipt) return { error: receipt.error };
    if (isVerifiedSupportReceipt(receipt, artifacts)) return { receipt };
    return { error: "The host did not return a verified redacted archive receipt." };
  } catch {
    return { error: "The host could not export the support bundle." };
  }
}

export function formatOptionalPct(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "Unknown";
  return `${Math.round(value * 10) / 10}%`;
}

export function formatOptionalTokens(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "Unknown";
  return value.toLocaleString("en-US");
}

export function formatOptionalMs(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "Unknown";
  return `${Math.round(value)} ms`;
}

export function formatOptionalUsd(value: number | null): string {
  if (value === null || !Number.isFinite(value)) return "Unknown";
  return `$${value.toFixed(3)}`;
}
