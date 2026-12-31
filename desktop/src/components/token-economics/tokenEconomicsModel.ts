// Token & Cache Economics model. Pure, dependency-free, strict.
// Fail-closed: unknown / stale telemetry is null, never 0 (Unknown != 0%).
// Two inputs map to one view model: the typed TokenEconomicsInput (rates + counts)
// and the live :8444 / `/v1/token-economics` JSON payload (fromLivePayload).
// Optional range / provider rollups let every metric follow the selected time range
// and provider filter (selectEconomics / selectHistogram); a missing rollup is Unknown.

export const LIVE_WINDOW_LABEL = "Live window";
export const DEFAULT_STALE_AFTER_MS = 15 * 60 * 1000;
export const TOKENS_PER_RATE_UNIT = 1_000_000;
export const TOP_MODELS_SHOWN = 6;

export const HISTOGRAM_RANGES = { "24h": "24hr", "3d": "3d", "7d": "7d", "30d": "30d", all: "All Time" } as const;
export type HistogramRange = keyof typeof HISTOGRAM_RANGES;
export const DEFAULT_HISTOGRAM_RANGE: HistogramRange = "7d";
const RANGE_KEYS = Object.keys(HISTOGRAM_RANGES) as HistogramRange[];

export const PROVIDER_KEYS = [
  "claude", "codex", "gemini", "bonsai", "ollama", "openai", "anthropic", "local", "other",
] as const;
export type ProviderKey = (typeof PROVIDER_KEYS)[number];
export const PROVIDER_LABELS: Record<ProviderKey, string> = {
  claude: "Claude",
  codex: "Codex",
  gemini: "Gemini",
  bonsai: "Bonsai",
  ollama: "Ollama",
  openai: "OpenAI",
  anthropic: "Anthropic",
  local: "Local",
  other: "Other",
};

/** Provider filter pills; `all` means no filter. */
export const PROVIDER_FILTERS = {
  all: "All", claude: "Claude", codex: "Codex", gemini: "Gemini", bonsai: "Bonsai", ollama: "Ollama",
} as const;
export type ProviderFilter = keyof typeof PROVIDER_FILTERS;
export const DEFAULT_PROVIDER_FILTER: ProviderFilter = "all";

/** Histogram stacking: cache split (Cached vs Uncached + Output) or one stack per provider. */
export const HISTOGRAM_MODES = { cache: "Cache", provider: "Provider" } as const;
export type HistogramMode = keyof typeof HISTOGRAM_MODES;
export const DEFAULT_HISTOGRAM_MODE: HistogramMode = "cache";

export const CACHED_SERIES_LABEL = "Cached Input";
export const UNCACHED_SERIES_LABEL = "Uncached + Output";

export interface TokenHistogramBucketInput {
  /** UTC ISO timestamp or UTC calendar day marking the bucket start. */
  start_at: string;
  cached_input_tokens: number;
  uncached_input_tokens: number;
  output_tokens: number;
  /** Provider key for per-provider stacking / filtering. Every row needs one for provider views. */
  provider?: string;
}

type HistogramBuckets = Partial<Record<HistogramRange, readonly TokenHistogramBucketInput[]>>;

interface CacheSplit {
  cachedInput: number;
  uncachedAndOutput: number;
}

interface HistogramBucket extends CacheSplit {
  startAt: string;
  /** Present only when every row in the range carried a provider. */
  byProvider?: Partial<Record<ProviderKey, CacheSplit>>;
}

interface TokenHistogram {
  buckets: HistogramBucket[];
  peak: number;
  total: number;
}

export type CostType = "input" | "cacheRead" | "cacheWrite" | "output";
export const COST_TYPES: readonly CostType[] = ["input", "cacheRead", "cacheWrite", "output"];
export const COST_TYPE_LABELS: Record<CostType, string> = {
  input: "Input",
  cacheRead: "Cache read",
  cacheWrite: "Cache write",
  output: "Output",
};

export interface TokenCounts {
  input: number | null;
  cacheRead: number | null;
  cacheWrite: number | null;
  output: number | null;
  reasoning: number | null;
}

/** USD per million tokens; null = rate unknown. */
export type RateCard = Record<CostType, number | null>;

export const CACHE_WRITE_TTLS = ["5m", "1h"] as const;
export type CacheWriteTtl = (typeof CACHE_WRITE_TTLS)[number];
export type CacheWriteRatesByTtl = Partial<Record<CacheWriteTtl, number | null>>;
export type CacheWriteMultipliersByTtl = Partial<Record<CacheWriteTtl, number | null>>;

export const DEFAULT_SERVICE_TIER = "standard";

/**
 * One effective-dated tariff entry in a BYOK rate catalog.
 * Keyed by `(provider, model, service_tier, effective_from_utc_ms)`.
 * Effective for any usage with `timestamp_utc_ms >= effective_from_utc_ms`
 * until the next revision's `effective_from_utc_ms` (never retroactively repriced).
 */
export interface VersionedRateCardEntry {
  provider: string;
  model: string;
  /** Defaults to `"standard"` when omitted or null. */
  service_tier?: string | null;
  /** UTC epoch milliseconds when this rate card takes effect (inclusive). */
  effective_from_utc_ms: number;
  rates: RateCard;
  /** Optional explicit TTL-keyed cache-write rates (USD per million tokens), e.g. `{ "5m": 5.0, "1h": 8.0 }`. */
  cache_write_rates_by_ttl?: Partial<Record<string, number | null>> | null;
  /** Optional TTL-keyed cache-write multipliers applied to `rates.input`, e.g. `{ "5m": 1.25, "1h": 2.0 }`. */
  cache_write_multipliers_by_ttl?: Partial<Record<string, number | null>> | null;
}

/**
 * Published Claude Opus 5.5 standard tariff with explicit 5m and 1h prompt-cache write rates
 * ($4.00/1M input, $0.20/1M cache read, $5.00/1M 5m write, $8.00/1M 1h write, $20.00/1M output).
 */
export const OPUS_5_5_STANDARD_RATE_CARD: VersionedRateCardEntry = {
  provider: "anthropic",
  model: "claude-opus-5-5",
  service_tier: DEFAULT_SERVICE_TIER,
  effective_from_utc_ms: Date.UTC(2026, 0, 1),
  rates: { input: 4.0, cacheRead: 0.2, cacheWrite: null, output: 20.0 },
  cache_write_rates_by_ttl: { "5m": 5.0, "1h": 8.0 },
};

export type CostSource = "provider_reported" | "versioned_rate_card" | "unpriced";

/** One timestamped BYOK usage segment for effective-date tariff pricing. */
export interface UsageSegmentInput {
  /** UTC epoch milliseconds when the usage occurred. */
  timestamp_utc_ms: number;
  provider: string;
  model: string;
  /** Defaults to `"standard"` when omitted or null. */
  service_tier?: string | null;
  tokens: Partial<TokenCounts>;
  /** Prompt-cache write TTL (e.g. `"5m"`, `"1h"`). Required when multiple TTL write rates apply. */
  cache_write_ttl?: string | null;
  /** Authoritative provider-reported USD cost; preserved verbatim whenever present. */
  provider_reported_cost_usd?: number | null;
  /** Optional provider-reported per-component USD cost breakdown. */
  provider_reported_costs?: Partial<Record<CostType, number | null>> | null;
}

export interface PricedUsageSegment {
  timestamp_utc_ms: number | null;
  provider: string;
  model: string;
  service_tier: string;
  tokens: TokenCounts;
  observed_tokens: number;
  priced_tokens: number;
  unpriced_tokens: number;
  /** Segment USD cost (provider-reported or rate-card priced subtotal); null when unpriced (never $0.00). */
  cost_usd: number | null;
  cost_source: CostSource;
  /** Effective timestamp of the tariff applied; null when provider-reported or unpriced. */
  applied_rate_effective_from_utc_ms: number | null;
  costs_by_type: Record<CostType, number | null>;
  cache_savings_usd: number | null;
  /** Signed net prompt-cache savings after subtracting cache-write premiums; null when unknown/ambiguous. */
  net_cache_savings_usd: number | null;
}

export interface VersionedPricingSummary {
  segments: PricedUsageSegment[];
  tokens: TokenCounts;
  /** True when at least one segment reported a missing (`null`) token count; aggregate token sums are lower bounds. */
  has_missing_counts: boolean;
  /** Alias for `has_missing_counts`: true when aggregate token counts are partial lower bounds. */
  partial: boolean;
  /** Per-component missing-count flags; true when at least one segment reported `null` for that component. */
  missing_counts_by_type: Record<keyof TokenCounts, boolean>;
  total_tokens: number;
  priced_tokens: number;
  unpriced_tokens: number;
  /** Ratio in [0, 1] (`unpriced_tokens / total_tokens`); null when total_tokens === 0. */
  unpriced_share: number | null;
  /** Percentage in [0, 100] (`unpriced_share * 100`); null when unpriced_share === null. */
  unpriced_pct: number | null;
  /** Sum of priced segments in USD; null when no segment was priced (never $0.00 for unknown rates). */
  priced_subtotal_usd: number | null;
  /** Sum of authoritative provider-reported USD costs; null when none were reported. */
  provider_reported_cost_usd: number | null;
  /** Sum of versioned rate-card estimated USD costs; null when none were estimated. */
  estimated_cost_usd: number | null;
  costs_by_type: Record<CostType, number | null>;
  cache_savings_usd: number | null;
  /** Signed net prompt-cache savings across all segments; null if any segment is unknown/ambiguous. */
  net_cache_savings_usd: number | null;
}

export interface BreakdownInput {
  name: string;
  /** Provider key (claude / codex / gemini) for colour; optional. */
  provider?: string | null;
  tokens: TokenCounts;
  rates: RateCard;
}

/** Counts for one time range (and optionally one provider). Rates default to the top-level card. */
export interface RollupInput {
  tokens: TokenCounts;
  rates?: RateCard;
  records?: number | null;
  providers?: BreakdownInput[];
  models?: BreakdownInput[];
  usageSegments?: readonly UsageSegmentInput[];
  rateCatalog?: readonly VersionedRateCardEntry[];
}

export interface RollupsInput {
  byRange?: Partial<Record<HistogramRange, RollupInput>>;
  byProvider?: Partial<Record<string, Partial<Record<HistogramRange, RollupInput>>>>;
}

export interface TokenEconomicsInput {
  /** ISO timestamp of the telemetry snapshot; null = never reported. */
  snapshotAt: string | null;
  nowMs: number;
  staleAfterMs?: number;
  tokens: TokenCounts;
  rates: RateCard;
  providers: BreakdownInput[];
  models: BreakdownInput[];
  bucketsByRange?: HistogramBuckets;
  rollups?: RollupsInput;
  /** Optional timestamped BYOK usage segments priced against `rateCatalog`. */
  usageSegments?: readonly UsageSegmentInput[];
  /** Effective-dated tariff catalog keyed by `(provider, model, service_tier, effective_from_utc_ms)`. */
  rateCatalog?: readonly VersionedRateCardEntry[];
}

export type Freshness = "fresh" | "stale" | "unknown";

export interface BreakdownRow {
  name: string;
  /** Provider key (claude / codex / gemini / ...) for bar colour; null when unknown. */
  provider: string | null;
  processedTokens: number | null;
  /** share of all processed tokens, 0..100, null when unknown */
  sharePct: number | null;
  cacheHitPct: number | null;
  costUsd: number | null;
  /** bar width = sharePct (as on the live panel), null when unknown */
  barPct: number | null;
}

export interface CostSegment {
  type: CostType;
  label: string;
  costUsd: number | null;
  pct: number | null;
}

/** Every value that follows the time-range / provider selection. */
export interface EconomicsMetrics {
  records: number | null;
  unpricedPct: number | null;
  unpricedTokens: number | null;
  unpricedShare: number | null;
  uncachedInputTokens: number | null;
  outputTokens: number | null;
  processedTokens: number | null;
  cacheSavingsUsd: number | null;
  /** Signed net prompt-cache savings after subtracting cache-write premiums; null when unknown. */
  netCacheSavingsUsd: number | null;
  cacheMultiplier: number | null;
  cachedInputTokens: number | null;
  cacheHitPct: number | null;
  uncachedAndOutputTokens: number | null;
  cacheWriteTokens: number | null;
  reasoningTokens: number | null;
  totalCostUsd: number | null;
  segments: CostSegment[];
  providers: BreakdownRow[];
  models: BreakdownRow[];
}

type RangeMetrics = Partial<Record<HistogramRange, EconomicsMetrics>>;

export interface TokenEconomicsRollups {
  byRange: RangeMetrics;
  byProvider: Partial<Record<ProviderKey, RangeMetrics>>;
}

export interface TokenEconomics extends EconomicsMetrics {
  /** False when the live payload reported no data; every value is then null. */
  available: boolean;
  error: string | null;
  freshness: Freshness;
  windowLabel: string;
  /** True only when every headline value is trustworthy. */
  known: boolean;
  histogramByRange: Partial<Record<HistogramRange, TokenHistogram>>;
  /** null = the source reported no rollups at all (legacy payload). */
  rollups: TokenEconomicsRollups | null;
}

export const ERROR_CODES = ["no_data", "unavailable", "stale", "malformed", "unauthorized", "error"] as const;
export type ErrorCode = (typeof ERROR_CODES)[number];
export const MAX_LABEL_LEN = 64;
export const UNKNOWN_LABEL = "Unknown";

/** Strict allowlist so untrusted JSON can never inject a CSS class. Unknown strings -> "other". */
export function safeProvider(v: unknown): ProviderKey | null {
  if (typeof v !== "string") return null;
  const k = v.trim().toLowerCase();
  return (PROVIDER_KEYS as readonly string[]).includes(k) ? (k as ProviderKey) : "other";
}

/** Exact allowlisted provider key (never "other"); used for rollup keys. */
function strictProvider(v: string): ProviderKey | null {
  const k = safeProvider(v);
  return k === null || k === "other" || k !== v.trim().toLowerCase() ? null : k;
}

/** Strip control/bidi chars and cap length; never render raw untrusted text unbounded. */
export function safeLabel(v: unknown, fallback: string = UNKNOWN_LABEL): string {
  if (typeof v !== "string") return fallback;
  // eslint-disable-next-line no-control-regex
  const t = v.replace(/[\u0000-\u001f\u007f-\u009f‎‏‪-‮⁦-⁩﻿]/g, "").trim();
  if (!t) return fallback;
  return t.length > MAX_LABEL_LEN ? `${t.slice(0, MAX_LABEL_LEN)}…` : t;
}

/** Map any server error text to a fixed reason code. */
export function safeErrorCode(v: unknown): ErrorCode {
  if (typeof v !== "string") return "no_data";
  const k = v.trim().toLowerCase();
  if ((ERROR_CODES as readonly string[]).includes(k)) return k as ErrorCode;
  if (/stale/.test(k)) return "stale";
  if (/unauth|forbidden|denied|token_invalid/.test(k)) return "unauthorized";
  if (/malformed|invalid|parse/.test(k)) return "malformed";
  if (/missing|no_data|empty/.test(k)) return "no_data";
  if (/unavailable|down|timeout/.test(k)) return "unavailable";
  return "error";
}

const isNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && v >= 0;
const isSignedNum = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const isRecord = (v: unknown): v is Record<string, unknown> =>
  typeof v === "object" && v !== null && !Array.isArray(v);
const num = (v: unknown): number | null => (isNum(v) ? v : null);
const signedNum = (v: unknown): number | null => (isSignedNum(v) ? v : null);
const listOf = <T>(v: unknown): T[] => (Array.isArray(v) ? (v as T[]) : []);

const UTC_BUCKET_START = /^\d{4}-\d{2}-\d{2}(?:T\d{2}:\d{2}:\d{2}(?:\.\d{1,3})?Z)?$/;

function bucketStart(value: unknown): string | null {
  if (typeof value !== "string" || !UTC_BUCKET_START.test(value)) return null;
  const ms = Date.parse(value);
  if (!Number.isFinite(ms)) return null;
  const iso = new Date(ms).toISOString();
  // Date.parse normalizes invalid dates, including February 30 and 24:00.
  const timeEnd = value.length === 10 ? 10 : 19;
  return iso.slice(0, timeEnd) === value.slice(0, timeEnd) ? iso : null;
}

function aggregateHistogram(rows: unknown): TokenHistogram | null {
  if (!Array.isArray(rows) || rows.length === 0) return null;

  const byStart = new Map<string, HistogramBucket>();
  let attributed = true;
  let peak = 0;
  let total = 0;
  for (const row of rows) {
    if (!isRecord(row)) return null;
    const startAt = bucketStart(row.start_at);
    const cached = num(row.cached_input_tokens);
    const uncached = num(row.uncached_input_tokens);
    const output = num(row.output_tokens);
    if (startAt === null || cached === null || uncached === null || output === null ||
        ![cached, uncached, output].every(Number.isSafeInteger)) return null;
    // A provider field that is present but not a provider string poisons the range.
    let provider: ProviderKey | null = null;
    if (row.provider === undefined) attributed = false;
    else if ((provider = safeProvider(row.provider)) === null) return null;

    const previous = byStart.get(startAt);
    const cachedInput = cached + (previous?.cachedInput ?? 0);
    const uncachedAndOutput = uncached + output + (previous?.uncachedAndOutput ?? 0);
    const bucketTotal = cachedInput + uncachedAndOutput;
    total += cached + uncached + output;
    if (!Number.isSafeInteger(bucketTotal) || !Number.isSafeInteger(total)) return null;
    peak = Math.max(peak, bucketTotal);
    const byProvider = { ...previous?.byProvider };
    if (provider !== null) {
      const p = byProvider[provider];
      byProvider[provider] = {
        cachedInput: cached + (p?.cachedInput ?? 0),
        uncachedAndOutput: uncached + output + (p?.uncachedAndOutput ?? 0),
      };
    }
    byStart.set(startAt, { startAt, cachedInput, uncachedAndOutput, byProvider });
  }

  const buckets = [...byStart.values()]
    .sort((a, b) => a.startAt.localeCompare(b.startAt))
    .map((b) => (attributed ? b : { startAt: b.startAt, cachedInput: b.cachedInput, uncachedAndOutput: b.uncachedAndOutput }));
  return { buckets, peak, total };
}

function histogramsByRange(raw: unknown): TokenEconomics["histogramByRange"] {
  const histograms: TokenEconomics["histogramByRange"] = {};
  if (!isRecord(raw)) return histograms;
  for (const range of RANGE_KEYS) {
    const histogram = aggregateHistogram(raw[range]);
    if (histogram !== null) histograms[range] = histogram;
  }
  return histograms;
}

function sumAll(values: Array<number | null>): number | null {
  let total = 0;
  for (const v of values) {
    if (!isNum(v)) return null;
    total += v;
  }
  return total;
}

export function costOf(tokens: number | null, rate: number | null): number | null {
  if (!isNum(tokens) || !isNum(rate)) return null;
  return (tokens / TOKENS_PER_RATE_UNIT) * rate;
}

/**
 * Signed net prompt-cache savings:
 * `((inputRate - cacheReadRate) * cacheReadTokens - (cacheWriteRate - inputRate) * cacheWriteTokens) / 1_000_000`.
 * Fails closed to `null` whenever counts or applicable rates are unknown or ambiguous.
 */
export function computeNetCacheSavingsUsd(params: {
  cacheReadTokens: number | null;
  cacheWriteTokens: number | null;
  inputRate: number | null;
  cacheReadRate: number | null;
  cacheWriteRate: number | null;
  cacheWriteRateAmbiguous?: boolean;
}): number | null {
  const { cacheReadTokens, cacheWriteTokens, inputRate, cacheReadRate, cacheWriteRate, cacheWriteRateAmbiguous } = params;
  if (!isNum(cacheReadTokens) || !isNum(cacheWriteTokens)) return null;
  if (!isNum(inputRate) || !isNum(cacheReadRate)) return null;
  const readDiscount = (cacheReadTokens / TOKENS_PER_RATE_UNIT) * (inputRate - cacheReadRate);
  if (cacheWriteTokens === 0) {
    return cacheWriteRateAmbiguous ? null : readDiscount;
  }
  if (cacheWriteRateAmbiguous || !isNum(cacheWriteRate)) return null;
  const writePremium = (cacheWriteTokens / TOKENS_PER_RATE_UNIT) * (cacheWriteRate - inputRate);
  return readDiscount - writePremium;
}

export function computeFreshness(
  snapshotAt: string | null,
  nowMs: number,
  staleAfterMs: number = DEFAULT_STALE_AFTER_MS,
): Freshness {
  if (snapshotAt === null) return "unknown";
  const t = Date.parse(snapshotAt);
  if (!Number.isFinite(t) || !Number.isFinite(nowMs)) return "unknown";
  const age = nowMs - t;
  if (age < 0 || age > staleAfterMs) return "stale";
  return "fresh";
}

function costsFor(tokens: TokenCounts, rates: RateCard): Record<CostType, number | null> {
  return {
    input: costOf(tokens.input, rates.input),
    cacheRead: costOf(tokens.cacheRead, rates.cacheRead),
    cacheWrite: costOf(tokens.cacheWrite, rates.cacheWrite),
    output: costOf(tokens.output, rates.output),
  };
}

function processedOf(t: TokenCounts): number | null {
  return sumAll([t.input, t.cacheRead, t.cacheWrite, t.output]);
}

/** Cached share of all input, cache writes included; the daemon and turn meter use the same ratio. */
function hitPctOf(t: TokenCounts): number | null {
  const denom = sumAll([t.input, t.cacheRead, t.cacheWrite]);
  if (denom === null || denom === 0 || !isNum(t.cacheRead)) return null;
  return (t.cacheRead / denom) * 100;
}

const sharePct = (part: number | null, whole: number | null): number | null =>
  part !== null && whole !== null && whole > 0 ? (part / whole) * 100 : null;
const barOf = (share: number | null): number | null => (share === null ? null : Math.min(100, share));

function segmentsOf(costs: Record<CostType, number | null>, total: number | null): CostSegment[] {
  return COST_TYPES.map((type) => ({
    type,
    label: COST_TYPE_LABELS[type],
    costUsd: costs[type],
    pct: total !== null && total > 0 && costs[type] !== null ? ((costs[type] as number) / total) * 100 : null,
  }));
}

const NULL_COSTS: Record<CostType, null> = { input: null, cacheRead: null, cacheWrite: null, output: null };

/** Normalize untrusted counts / rates: anything not a finite non-negative number is null (Unknown). */
function countsOf(v: unknown): TokenCounts {
  const r = isRecord(v) ? v : {};
  return { input: num(r.input), cacheRead: num(r.cacheRead), cacheWrite: num(r.cacheWrite), output: num(r.output), reasoning: num(r.reasoning) };
}

function ratesOf(v: unknown): RateCard {
  const r = isRecord(v) ? v : {};
  return { input: num(r.input), cacheRead: num(r.cacheRead), cacheWrite: num(r.cacheWrite), output: num(r.output) };
}

function emptyMetrics(): EconomicsMetrics {
  return {
    records: null,
    unpricedPct: null,
    unpricedTokens: null,
    unpricedShare: null,
    uncachedInputTokens: null,
    outputTokens: null,
    processedTokens: null,
    cacheSavingsUsd: null,
    netCacheSavingsUsd: null,
    cacheMultiplier: null,
    cachedInputTokens: null,
    cacheHitPct: null,
    uncachedAndOutputTokens: null,
    cacheWriteTokens: null,
    reasoningTokens: null,
    totalCostUsd: null,
    segments: segmentsOf(NULL_COSTS, null),
    providers: [],
    models: [],
  };
}

function breakdownRows(items: BreakdownInput[], fresh: boolean, totalProcessed: number | null): BreakdownRow[] {
  const rows = items.filter(isRecord).map((it) => {
    const tokens = countsOf(it.tokens);
    const c = costsFor(tokens, ratesOf(it.rates));
    const processed = fresh ? processedOf(tokens) : null;
    const share = sharePct(processed, totalProcessed);
    return {
      name: safeLabel(it.name),
      provider: safeProvider(it.provider),
      processedTokens: processed,
      sharePct: share,
      cacheHitPct: fresh ? hitPctOf(tokens) : null,
      costUsd: fresh ? sumAll(COST_TYPES.map((k) => c[k])) : null,
      barPct: barOf(share),
    };
  });
  return rows.sort((a, b) => (b.processedTokens ?? -1) - (a.processedTokens ?? -1));
}


function computeMetrics(
  t: TokenCounts,
  rates: RateCard,
  providers: BreakdownInput[],
  models: BreakdownInput[],
  fresh: boolean,
  records: number | null,
): EconomicsMetrics {
  // Stale: keep row names so the breakdown shows which buckets exist, every value Unknown.
  if (!fresh) return { ...emptyMetrics(), providers: breakdownRows(providers, false, null), models: breakdownRows(models, false, null) };
  const costs = costsFor(t, rates);
  const totalCost = sumAll(COST_TYPES.map((k) => costs[k]));

  // Savings = what cache reads would have cost at the full input rate, minus what they did cost.
  let savings: number | null = null;
  let multiplier: number | null = null;
  if (isNum(t.cacheRead) && isNum(rates.input) && isNum(rates.cacheRead)) {
    savings = (t.cacheRead / TOKENS_PER_RATE_UNIT) * (rates.input - rates.cacheRead);
    if (totalCost !== null && totalCost > 0) multiplier = savings / totalCost;
  }
  const netSavings = computeNetCacheSavingsUsd({
    cacheReadTokens: t.cacheRead,
    cacheWriteTokens: t.cacheWrite,
    inputRate: rates.input,
    cacheReadRate: rates.cacheRead,
    cacheWriteRate: rates.cacheWrite,
  });
  const processed = processedOf(t);

  return {
    records,
    unpricedPct: null,
    unpricedTokens: null,
    unpricedShare: null,
    uncachedInputTokens: num(t.input),
    outputTokens: num(t.output),
    processedTokens: processed,
    cacheSavingsUsd: savings,
    netCacheSavingsUsd: netSavings,
    cacheMultiplier: multiplier,
    cachedInputTokens: num(t.cacheRead),
    cacheHitPct: hitPctOf(t),
    uncachedAndOutputTokens: sumAll([t.input, t.output]),
    cacheWriteTokens: num(t.cacheWrite),
    reasoningTokens: num(t.reasoning),
    totalCostUsd: totalCost,
    segments: segmentsOf(costs, totalCost),
    providers: breakdownRows(providers, true, processed),
    models: breakdownRows(models, true, processed),
  };
}

/** Parse range-keyed rollups ({ [range]: X }) with `one`; invalid entries are dropped (Unknown). */
function rangeRollups(raw: unknown, one: (v: unknown) => EconomicsMetrics | null): RangeMetrics {
  const out: RangeMetrics = {};
  if (!isRecord(raw)) return out;
  for (const range of RANGE_KEYS) {
    const m = one(raw[range]);
    if (m !== null) out[range] = m;
  }
  return out;
}

function parseRollups(
  raw: unknown,
  byRangeKey: string,
  byProviderKey: string,
  one: (v: unknown) => EconomicsMetrics | null,
): TokenEconomicsRollups {
  const rollups: TokenEconomicsRollups = { byRange: {}, byProvider: {} };
  if (!isRecord(raw)) return rollups;
  rollups.byRange = rangeRollups(raw[byRangeKey], one);
  const bp = raw[byProviderKey];
  if (isRecord(bp)) {
    for (const [key, value] of Object.entries(bp)) {
      const provider = strictProvider(key);
      if (provider !== null) rollups.byProvider[provider] = rangeRollups(value, one);
    }
  }
  return rollups;
}

// ---------------------------------------------------------------------------
// Versioned-rate BYOK tariff pricing (effective-date lookup).
// Adding a newer catalog revision never retroactively reprices earlier usage.
// Provider-reported costs are preserved verbatim; unknown rates stay null.
// ---------------------------------------------------------------------------

function normalizeTariffPart(v: unknown): string | null {
  if (typeof v !== "string") return null;
  const k = v.trim().toLowerCase();
  return k.length > 0 ? k : null;
}

function normalizeServiceTier(v: unknown): string | null {
  if (v === undefined || v === null) return DEFAULT_SERVICE_TIER;
  if (typeof v !== "string") return null;
  const k = v.trim().toLowerCase();
  return k.length > 0 ? k : DEFAULT_SERVICE_TIER;
}

function tariffBucketKey(provider: string, model: string, serviceTier: string): string {
  return `${provider}\0${model}\0${serviceTier}`;
}

interface NormalizedTariffEntry {
  entry: VersionedRateCardEntry;
  effectiveFromUtcMs: number;
  rates: RateCard;
  cacheWriteRatesByTtl: Map<string, number | null>;
  /** True when multiple catalog entries share the same `(provider, model, service_tier, effective_from_utc_ms)` key. */
  ambiguous: boolean;
}

function mergeTtlRate(byTtl: Map<string, number | null>, ttl: string, candidate: number | null): void {
  if (byTtl.has(ttl)) {
    const existing = byTtl.get(ttl) ?? null;
    if (existing === null || candidate === null || Math.abs(existing - candidate) > 1e-9) {
      byTtl.set(ttl, null);
    }
  } else {
    byTtl.set(ttl, candidate);
  }
}

function normalizeCacheWriteRatesByTtl(raw: Record<string, unknown>, inputRate: number | null): Map<string, number | null> {
  const byTtl = new Map<string, number | null>();
  if (isRecord(raw.cache_write_rates_by_ttl)) {
    for (const [k, v] of Object.entries(raw.cache_write_rates_by_ttl)) {
      const ttl = normalizeTariffPart(k);
      if (ttl === null) continue;
      mergeTtlRate(byTtl, ttl, num(v));
    }
  }
  if (isRecord(raw.cache_write_multipliers_by_ttl)) {
    for (const [k, v] of Object.entries(raw.cache_write_multipliers_by_ttl)) {
      const ttl = normalizeTariffPart(k);
      if (ttl === null) continue;
      const mult = num(v);
      const derived = mult !== null && isNum(inputRate) ? inputRate * mult : null;
      mergeTtlRate(byTtl, ttl, derived);
    }
  }
  return byTtl;
}

function resolveCacheWriteRate(
  matched: NormalizedTariffEntry,
  ttlRaw: unknown,
): { rate: number | null; ambiguous: boolean; explicitTtlInvalid: boolean } {
  if (ttlRaw !== undefined && ttlRaw !== null) {
    const ttl = normalizeTariffPart(ttlRaw);
    if (ttl === null) return { rate: null, ambiguous: true, explicitTtlInvalid: true };
    if (matched.cacheWriteRatesByTtl.size > 0) {
      if (!matched.cacheWriteRatesByTtl.has(ttl)) {
        return { rate: null, ambiguous: false, explicitTtlInvalid: true };
      }
      return { rate: matched.cacheWriteRatesByTtl.get(ttl) ?? null, ambiguous: false, explicitTtlInvalid: false };
    }
    return { rate: null, ambiguous: false, explicitTtlInvalid: true };
  }

  // No TTL specified on the segment.
  if (matched.cacheWriteRatesByTtl.size > 1) {
    return { rate: null, ambiguous: true, explicitTtlInvalid: false };
  }
  if (matched.cacheWriteRatesByTtl.size === 1) {
    const onlyRate = [...matched.cacheWriteRatesByTtl.values()][0] ?? null;
    if (
      matched.rates.cacheWrite !== null &&
      onlyRate !== null &&
      Math.abs(matched.rates.cacheWrite - onlyRate) > 1e-9
    ) {
      return { rate: null, ambiguous: true, explicitTtlInvalid: false };
    }
    return { rate: onlyRate, ambiguous: false, explicitTtlInvalid: false };
  }
  return { rate: matched.rates.cacheWrite, ambiguous: false, explicitTtlInvalid: false };
}

function indexRateCatalog(catalog: readonly VersionedRateCardEntry[]): Map<string, NormalizedTariffEntry[]> {
  const buckets = new Map<string, Map<number, NormalizedTariffEntry>>();
  if (Array.isArray(catalog)) {
    for (const raw of catalog) {
      if (!isRecord(raw)) continue;
      const provider = normalizeTariffPart(raw.provider);
      const model = normalizeTariffPart(raw.model);
      const tier = normalizeServiceTier(raw.service_tier);
      const effective = num(raw.effective_from_utc_ms);
      if (provider === null || model === null || tier === null || effective === null || !isRecord(raw.rates)) continue;
      const key = tariffBucketKey(provider, model, tier);
      let byEffective = buckets.get(key);
      if (byEffective === undefined) {
        byEffective = new Map<number, NormalizedTariffEntry>();
        buckets.set(key, byEffective);
      }
      const existing = byEffective.get(effective);
      if (existing !== undefined) {
        existing.ambiguous = true;
      } else {
        const parsedRates = ratesOf(raw.rates);
        byEffective.set(effective, {
          entry: raw as unknown as VersionedRateCardEntry,
          effectiveFromUtcMs: effective,
          rates: parsedRates,
          cacheWriteRatesByTtl: normalizeCacheWriteRatesByTtl(raw, parsedRates.input),
          ambiguous: false,
        });
      }
    }
  }
  const index = new Map<string, NormalizedTariffEntry[]>();
  for (const [key, byEffective] of buckets.entries()) {
    const list = [...byEffective.values()].sort((a, b) => a.effectiveFromUtcMs - b.effectiveFromUtcMs);
    index.set(key, list);
  }
  return index;
}

function lookupIndexedTariff(
  index: Map<string, NormalizedTariffEntry[]>,
  provider: string,
  model: string,
  timestampUtcMs: number,
  serviceTier: string | null = DEFAULT_SERVICE_TIER,
): NormalizedTariffEntry | null {
  if (!isNum(timestampUtcMs)) return null;
  const p = normalizeTariffPart(provider);
  const m = normalizeTariffPart(model);
  const tier = normalizeServiceTier(serviceTier);
  if (p === null || m === null || tier === null) return null;
  const list = index.get(tariffBucketKey(p, m, tier));
  if (list === undefined || list.length === 0) return null;

  // Rightmost entry with effectiveFromUtcMs <= timestampUtcMs (upper bound - 1).
  let lo = 0;
  let hi = list.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (list[mid].effectiveFromUtcMs <= timestampUtcMs) lo = mid + 1;
    else hi = mid;
  }
  if (lo === 0) return null;
  const hit = list[lo - 1];
  return hit.ambiguous ? null : hit;
}

/**
 * Look up the active tariff for `(provider, model, service_tier)` at `timestampUtcMs`.
 * Returns the entry with the greatest `effective_from_utc_ms <= timestampUtcMs`,
 * or `null` if none is in force yet or if duplicate entries share that key
 * (never falls back to future revisions or depends on catalog order).
 */
export function lookupVersionedRateCard(
  catalog: readonly VersionedRateCardEntry[],
  provider: string,
  model: string,
  timestampUtcMs: number,
  serviceTier: string | null = DEFAULT_SERVICE_TIER,
): VersionedRateCardEntry | null {
  const hit = lookupIndexedTariff(indexRateCatalog(catalog), provider, model, timestampUtcMs, serviceTier);
  return hit === null ? null : hit.entry;
}

function priceSegmentWithIndex(
  seg: UsageSegmentInput,
  index: Map<string, NormalizedTariffEntry[]>,
): PricedUsageSegment {
  const ts = num(seg.timestamp_utc_ms);
  const tier = normalizeServiceTier(seg.service_tier) ?? DEFAULT_SERVICE_TIER;
  const tokens = countsOf(seg.tokens);
  let observedTokens = 0;
  for (const k of COST_TYPES) {
    const tok = tokens[k];
    if (tok !== null) observedTokens += tok;
  }

  // Look up the active tariff for net cache savings (and for rate-card pricing when provider cost is absent).
  const matched =
    ts !== null ? lookupIndexedTariff(index, seg.provider, seg.model, ts, seg.service_tier ?? DEFAULT_SERVICE_TIER) : null;
  const writeRateRes =
    matched !== null ? resolveCacheWriteRate(matched, seg.cache_write_ttl) : { rate: null, ambiguous: false, explicitTtlInvalid: false };
  const netCacheSavings =
    matched !== null
      ? computeNetCacheSavingsUsd({
          cacheReadTokens: tokens.cacheRead,
          cacheWriteTokens: tokens.cacheWrite,
          inputRate: matched.rates.input,
          cacheReadRate: matched.rates.cacheRead,
          cacheWriteRate: writeRateRes.rate,
          cacheWriteRateAmbiguous:
            writeRateRes.explicitTtlInvalid || (tokens.cacheWrite !== null && tokens.cacheWrite > 0 && writeRateRes.ambiguous),
        })
      : null;

  // 1. Preserve authoritative provider-reported cost whenever present.
  const reportedCost = num(seg.provider_reported_cost_usd);
  if (reportedCost !== null) {
    const rawSplit = isRecord(seg.provider_reported_costs) ? seg.provider_reported_costs : null;
    const costsByType: Record<CostType, number | null> = {
      input: rawSplit ? num(rawSplit.input) : null,
      cacheRead: rawSplit ? num(rawSplit.cacheRead) : null,
      cacheWrite: rawSplit ? num(rawSplit.cacheWrite) : null,
      output: rawSplit ? num(rawSplit.output) : null,
    };
    return {
      timestamp_utc_ms: ts,
      provider: safeLabel(seg.provider),
      model: safeLabel(seg.model),
      service_tier: tier,
      tokens,
      observed_tokens: observedTokens,
      priced_tokens: observedTokens,
      unpriced_tokens: 0,
      cost_usd: reportedCost,
      cost_source: "provider_reported",
      applied_rate_effective_from_utc_ms: null,
      costs_by_type: costsByType,
      cache_savings_usd: null,
      net_cache_savings_usd: netCacheSavings,
    };
  }

  // 2. Otherwise price using the rate card in force at `timestamp_utc_ms`.
  if (matched === null) {
    return {
      timestamp_utc_ms: ts,
      provider: safeLabel(seg.provider),
      model: safeLabel(seg.model),
      service_tier: tier,
      tokens,
      observed_tokens: observedTokens,
      priced_tokens: 0,
      unpriced_tokens: observedTokens,
      cost_usd: null,
      cost_source: "unpriced",
      applied_rate_effective_from_utc_ms: null,
      costs_by_type: { ...NULL_COSTS },
      cache_savings_usd: null,
      net_cache_savings_usd: null,
    };
  }

  const rates = matched.rates;
  const costsByType: Record<CostType, number | null> = { ...NULL_COSTS };
  let pricedTokens = 0;
  let unpricedTokens = 0;
  let subtotal = 0;
  let hasPricedPositive = false;
  let hasPricedComponent = false;

  for (const k of COST_TYPES) {
    const tok = tokens[k];
    const rate = k === "cacheWrite" ? writeRateRes.rate : rates[k];
    const componentCost = costOf(tok, rate);
    costsByType[k] = componentCost;
    if (componentCost !== null) hasPricedComponent = true;
    if (tok === null || tok === 0) continue;
    if (rate !== null) {
      subtotal += (tok / TOKENS_PER_RATE_UNIT) * rate;
      pricedTokens += tok;
      hasPricedPositive = true;
    } else {
      unpricedTokens += tok;
    }
  }

  const priced = hasPricedPositive || (observedTokens === 0 && hasPricedComponent);
  let cacheSavings: number | null = null;
  if (isNum(tokens.cacheRead) && isNum(rates.input) && isNum(rates.cacheRead)) {
    cacheSavings = (tokens.cacheRead / TOKENS_PER_RATE_UNIT) * (rates.input - rates.cacheRead);
  }

  return {
    timestamp_utc_ms: ts,
    provider: safeLabel(seg.provider),
    model: safeLabel(seg.model),
    service_tier: tier,
    tokens,
    observed_tokens: observedTokens,
    priced_tokens: pricedTokens,
    unpriced_tokens: unpricedTokens,
    cost_usd: priced ? subtotal : null,
    cost_source: priced ? "versioned_rate_card" : "unpriced",
    applied_rate_effective_from_utc_ms: priced ? matched.effectiveFromUtcMs : null,
    costs_by_type: costsByType,
    cache_savings_usd: cacheSavings,
    net_cache_savings_usd: netCacheSavings,
  };
}

/** Price one timestamped usage segment against a versioned BYOK rate catalog. */
export function priceUsageSegment(
  segment: UsageSegmentInput,
  catalog: readonly VersionedRateCardEntry[],
): PricedUsageSegment {
  return priceSegmentWithIndex(segment, indexRateCatalog(catalog));
}

/**
 * Price a list of timestamped BYOK usage segments using effective-date tariff pricing.
 * Preserves provider-reported costs, tracks `unpriced_tokens` / `unpriced_share` cleanly,
 * never reports unknown rates as `$0.00`, and preserves exact token totals.
 */
export function priceUsageSegments(
  segments: readonly UsageSegmentInput[],
  catalog: readonly VersionedRateCardEntry[],
): VersionedPricingSummary {
  const index = indexRateCatalog(catalog);
  const pricedSegments = Array.isArray(segments)
    ? segments.filter((s): s is UsageSegmentInput => isRecord(s)).map((s) => priceSegmentWithIndex(s, index))
    : [];

  const tokenKeys: ReadonlyArray<keyof TokenCounts> = ["input", "cacheRead", "cacheWrite", "output", "reasoning"];
  const totalCounts: TokenCounts = { input: null, cacheRead: null, cacheWrite: null, output: null, reasoning: null };
  const missingCountsByType: Record<keyof TokenCounts, boolean> = {
    input: false,
    cacheRead: false,
    cacheWrite: false,
    output: false,
    reasoning: false,
  };
  let hasMissingCounts = false;
  if (pricedSegments.length > 0) {
    for (const key of tokenKeys) {
      let sum = 0;
      let hasKnown = false;
      let hasMissing = false;
      for (const s of pricedSegments) {
        const v = s.tokens[key];
        if (isNum(v)) {
          sum += v;
          hasKnown = true;
        } else {
          hasMissing = true;
        }
      }
      totalCounts[key] = hasKnown ? sum : null;
      missingCountsByType[key] = hasMissing;
      if (hasMissing) hasMissingCounts = true;
    }
  }

  let totalTokens = 0;
  let pricedTokens = 0;
  let unpricedTokens = 0;
  let pricedSubtotal = 0;
  let hasAnyPriced = false;
  let providerReportedTotal = 0;
  let hasProviderReported = false;
  let estimatedTotal = 0;
  let hasEstimated = false;
  let cacheSavingsTotal = 0;
  let hasCacheSavings = false;
  let netCacheSavingsTotal = 0;
  let allNetCacheSavingsKnown = pricedSegments.length > 0;

  const costSums: Record<CostType, number> = { input: 0, cacheRead: 0, cacheWrite: 0, output: 0 };
  const hasCostType: Record<CostType, boolean> = { input: false, cacheRead: false, cacheWrite: false, output: false };

  for (const s of pricedSegments) {
    totalTokens += s.observed_tokens;
    pricedTokens += s.priced_tokens;
    unpricedTokens += s.unpriced_tokens;
    if (s.cost_usd !== null) {
      pricedSubtotal += s.cost_usd;
      hasAnyPriced = true;
      if (s.cost_source === "provider_reported") {
        providerReportedTotal += s.cost_usd;
        hasProviderReported = true;
      } else if (s.cost_source === "versioned_rate_card") {
        estimatedTotal += s.cost_usd;
        hasEstimated = true;
      }
    }
    if (s.cache_savings_usd !== null) {
      cacheSavingsTotal += s.cache_savings_usd;
      hasCacheSavings = true;
    }
    if (s.net_cache_savings_usd !== null) {
      netCacheSavingsTotal += s.net_cache_savings_usd;
    } else {
      allNetCacheSavingsKnown = false;
    }
    for (const k of COST_TYPES) {
      const c = s.costs_by_type[k];
      if (c !== null) {
        costSums[k] += c;
        hasCostType[k] = true;
      }
    }
  }

  const unpricedShare = totalTokens > 0 ? unpricedTokens / totalTokens : null;
  const costsByType: Record<CostType, number | null> = {
    input: hasCostType.input ? costSums.input : null,
    cacheRead: hasCostType.cacheRead ? costSums.cacheRead : null,
    cacheWrite: hasCostType.cacheWrite ? costSums.cacheWrite : null,
    output: hasCostType.output ? costSums.output : null,
  };

  return {
    segments: pricedSegments,
    tokens: totalCounts,
    has_missing_counts: hasMissingCounts,
    partial: hasMissingCounts,
    missing_counts_by_type: missingCountsByType,
    total_tokens: totalTokens,
    priced_tokens: pricedTokens,
    unpriced_tokens: unpricedTokens,
    unpriced_share: unpricedShare,
    unpriced_pct: unpricedShare === null ? null : unpricedShare * 100,
    priced_subtotal_usd: hasAnyPriced ? pricedSubtotal : null,
    provider_reported_cost_usd: hasProviderReported ? providerReportedTotal : null,
    estimated_cost_usd: hasEstimated ? estimatedTotal : null,
    costs_by_type: costsByType,
    cache_savings_usd: hasCacheSavings ? cacheSavingsTotal : null,
    net_cache_savings_usd: allNetCacheSavingsKnown ? netCacheSavingsTotal : null,
  };
}

function breakdownFromPricedSegments(
  segments: readonly PricedUsageSegment[],
  groupBy: "provider" | "model",
  totalProcessed: number | null,
): BreakdownRow[] {
  const acc = new Map<
    string,
    { name: string; provider: ProviderKey | null; tokens: number; input: number; cacheRead: number; cacheWrite: number; hasHit: boolean; cost: number; hasCost: boolean }
  >();
  for (const s of segments) {
    const prov = safeProvider(s.provider);
    const key = groupBy === "provider" ? (prov ?? s.provider) : `${prov ?? ""}\0${s.model}`;
    const name = groupBy === "provider" ? (prov ? PROVIDER_LABELS[prov] : s.provider) : s.model;
    let row = acc.get(key);
    if (row === undefined) {
      row = { name, provider: prov, tokens: 0, input: 0, cacheRead: 0, cacheWrite: 0, hasHit: true, cost: 0, hasCost: false };
      acc.set(key, row);
    }
    row.tokens += s.observed_tokens;
    if (s.tokens.input !== null && s.tokens.cacheRead !== null && s.tokens.cacheWrite !== null) {
      row.input += s.tokens.input;
      row.cacheRead += s.tokens.cacheRead;
      row.cacheWrite += s.tokens.cacheWrite;
    } else {
      row.hasHit = false;
    }
    if (s.cost_usd !== null) {
      row.cost += s.cost_usd;
      row.hasCost = true;
    }
  }
  return [...acc.values()]
    .map((r) => {
      const share = sharePct(r.tokens, totalProcessed);
      const hitDenom = r.input + r.cacheRead + r.cacheWrite;
      return {
        name: r.name,
        provider: r.provider,
        processedTokens: r.tokens,
        sharePct: share,
        cacheHitPct: r.hasHit && hitDenom > 0 ? (r.cacheRead / hitDenom) * 100 : null,
        costUsd: r.hasCost ? r.cost : null,
        barPct: barOf(share),
      };
    })
    .sort((a, b) => (b.processedTokens ?? -1) - (a.processedTokens ?? -1));
}

function computeVersionedMetrics(
  usageSegments: readonly UsageSegmentInput[],
  rateCatalog: readonly VersionedRateCardEntry[],
  providers: BreakdownInput[],
  models: BreakdownInput[],
  fresh: boolean,
  records: number | null,
): EconomicsMetrics {
  if (!fresh) {
    return { ...emptyMetrics(), providers: breakdownRows(providers, false, null), models: breakdownRows(models, false, null) };
  }
  const summary = priceUsageSegments(usageSegments, rateCatalog);
  const t = summary.tokens;
  const hasObservedBillable = COST_TYPES.some((k) => t[k] !== null);
  const processed = processedOf(t) ?? (hasObservedBillable ? summary.total_tokens : null);
  const totalCost = summary.priced_subtotal_usd;
  const savings = summary.cache_savings_usd;
  const multiplier = savings !== null && totalCost !== null && totalCost > 0 ? savings / totalCost : null;
  return {
    records: records ?? summary.segments.length,
    unpricedPct: summary.unpriced_pct,
    unpricedTokens: summary.segments.length > 0 ? summary.unpriced_tokens : null,
    unpricedShare: summary.unpriced_share,
    uncachedInputTokens: t.input,
    outputTokens: t.output,
    processedTokens: processed,
    cacheSavingsUsd: savings,
    netCacheSavingsUsd: summary.net_cache_savings_usd,
    cacheMultiplier: multiplier,
    cachedInputTokens: t.cacheRead,
    cacheHitPct:
      summary.missing_counts_by_type.input || summary.missing_counts_by_type.cacheRead || summary.missing_counts_by_type.cacheWrite
        ? null
        : hitPctOf(t),
    uncachedAndOutputTokens: sumAll([t.input, t.output]),
    cacheWriteTokens: t.cacheWrite,
    reasoningTokens: t.reasoning,
    totalCostUsd: totalCost,
    segments: segmentsOf(summary.costs_by_type, sumAll(COST_TYPES.map((k) => summary.costs_by_type[k]))),
    providers:
      providers.length > 0
        ? breakdownRows(providers, true, processed)
        : breakdownFromPricedSegments(summary.segments, "provider", processed),
    models:
      models.length > 0
        ? breakdownRows(models, true, processed)
        : breakdownFromPricedSegments(summary.segments, "model", processed),
  };
}

export function computeTokenEconomics(input: TokenEconomicsInput): TokenEconomics {
  const freshness = computeFreshness(input.snapshotAt, input.nowMs, input.staleAfterMs);
  const fresh = freshness === "fresh";
  const m = Array.isArray(input.usageSegments)
    ? computeVersionedMetrics(input.usageSegments, input.rateCatalog ?? [], input.providers, input.models, fresh, null)
    : computeMetrics(input.tokens, input.rates, input.providers, input.models, fresh, null);

  const typedRollup = (v: unknown): EconomicsMetrics | null => {
    if (!isRecord(v)) return null;
    if (Array.isArray(v.usageSegments)) {
      const catalog = Array.isArray(v.rateCatalog) ? (v.rateCatalog as readonly VersionedRateCardEntry[]) : (input.rateCatalog ?? []);
      return computeVersionedMetrics(
        v.usageSegments as readonly UsageSegmentInput[],
        catalog,
        listOf(v.providers),
        listOf(v.models),
        true,
        num(v.records),
      );
    }
    if (!isRecord(v.tokens)) return null;
    const rates = isRecord(v.rates) ? ratesOf(v.rates) : input.rates;
    return computeMetrics(countsOf(v.tokens), rates, listOf(v.providers), listOf(v.models), true, num(v.records));
  };

  return {
    ...m,
    available: true,
    error: null,
    freshness,
    windowLabel: LIVE_WINDOW_LABEL,
    known: fresh && m.processedTokens !== null && m.cacheSavingsUsd !== null && m.cacheHitPct !== null,
    histogramByRange: fresh ? histogramsByRange(input.bucketsByRange) : {},
    rollups:
      input.rollups === undefined
        ? null
        : fresh
          ? parseRollups(input.rollups, "byRange", "byProvider", typedRollup)
          : { byRange: {}, byProvider: {} },
  };
}

/** Matches the live :8444 panel: B 2dp, M 1dp, K 1dp. */
export function formatTokens(n: number | null): string {
  if (n === null) return UNKNOWN_LABEL;
  if (n >= 1e9) return `${(n / 1e9).toFixed(2)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(1)}K`;
  return String(Math.round(n));
}

export function formatUsd(n: number | null): string {
  return n === null
    ? UNKNOWN_LABEL
    : `$${n.toLocaleString("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}

/** Signed USD formatter (`+$0.36`, `-$0.40`, `Unknown`); normalizes `-0` to `+$0.00`. */
export function formatSignedUsd(n: number | null): string {
  if (n === null || !Number.isFinite(n)) return UNKNOWN_LABEL;
  const normalized = Object.is(n, -0) || Math.abs(n) < 0.005 ? 0 : n;
  const sign = normalized < 0 ? "-" : "+";
  const formatted = Math.abs(normalized).toLocaleString("en-US", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
  return `${sign}$${formatted}`;
}

export function formatPct(n: number | null): string {
  return n === null ? UNKNOWN_LABEL : `${n.toFixed(1)}%`;
}

/** Live shows "<n>x raw cost"; this returns the "<n>x" part (1 decimal, trailing zero dropped). */
export function formatMultiplier(n: number | null): string {
  return n === null ? UNKNOWN_LABEL : `${Number(n.toFixed(1))}x`;
}

export function formatCount(n: number | null): string {
  return n === null ? UNKNOWN_LABEL : Math.round(n).toLocaleString("en-US");
}

// ---------------------------------------------------------------------------
// Live payload (:8444 `token_economics` / `/v1/token-economics`) adapter.
// Missing, malformed, or negative numbers become null (Unknown), never 0.
// ---------------------------------------------------------------------------

interface LiveTotals {
  processed_tokens?: number | null;
  cached_input_tokens?: number | null;
  uncached_input_tokens?: number | null;
  cache_write_tokens?: number | null;
  output_tokens?: number | null;
  reasoning_tokens?: number | null;
  cache_hit_pct?: number | null;
  total_cost_usd?: number | null;
  cache_savings_usd?: number | null;
  net_cache_savings_usd?: number | null;
  savings_multiplier?: number | null;
  unpriced_pct?: number | null;
  unpriced_tokens?: number | null;
  unpriced_share?: number | null;
  records?: number | null;
}

interface LiveBreakdownRow {
  provider?: string;
  label?: string;
  model?: string;
  tokens?: number | null;
  share_pct?: number | null;
  cost_usd?: number | null;
  cache_hit_pct?: number | null;
}

/** Same shape as the headline totals, scoped to one range (and optionally one provider). */
export interface LiveRollup {
  totals?: LiveTotals;
  cost_by_type?: { input?: number | null; cache_read?: number | null; cache_write?: number | null; output?: number | null };
  by_provider?: LiveBreakdownRow[];
  by_model?: LiveBreakdownRow[];
}

export interface LiveTokenEconomicsPayload extends LiveRollup {
  available?: boolean;
  error?: string;
  window?: { since_day?: string | null; until_day?: string | null; read_at?: string | null };
  /** Observed token buckets for each supported range, independent of the headline window. */
  buckets_by_range?: HistogramBuckets;
  /** Optional per-range (and per-provider, per-range) rollups that drive every metric. */
  rollups?: {
    by_range?: Partial<Record<HistogramRange, LiveRollup>>;
    by_provider?: Partial<Record<string, Partial<Record<HistogramRange, LiveRollup>>>>;
  };
}

function unavailable(error: string, freshness: Freshness = "unknown"): TokenEconomics {
  return {
    ...emptyMetrics(),
    available: false,
    error,
    freshness,
    windowLabel: LIVE_WINDOW_LABEL,
    known: false,
    histogramByRange: {},
    rollups: null,
  };
}

/** Daemon breakdown rows nest their counts under `totals` and name the provider by key. */
function daemonRow(r: Record<string, unknown>, t: Record<string, unknown>, nameKey: "label" | "model", whole: number | null): BreakdownRow {
  const provider = safeProvider(r.provider);
  const tokens = num(t.processed_tokens);
  const share = sharePct(tokens, whole);
  const providerName = provider !== null && provider !== "other" ? PROVIDER_LABELS[provider] : safeLabel(r.provider);
  return {
    name: nameKey === "label" ? providerName : safeLabel(r.model),
    provider,
    processedTokens: tokens,
    sharePct: share,
    cacheHitPct: num(t.cache_hit_pct),
    costUsd: num(t.total_cost_usd),
    barPct: barOf(share),
  };
}

function liveRows(list: unknown, nameKey: "label" | "model", whole: number | null): BreakdownRow[] {
  return listOf<unknown>(list).filter(isRecord).map((r) => {
    if (isRecord(r.totals)) return daemonRow(r, r.totals, nameKey, whole);
    const share = num(r.share_pct);
    return {
      name: safeLabel(r[nameKey]),
      provider: safeProvider(r.provider),
      processedTokens: num(r.tokens),
      sharePct: share,
      cacheHitPct: num(r.cache_hit_pct),
      costUsd: num(r.cost_usd),
      barPct: barOf(share),
    };
  });
}

/**
 * Metrics from a live totals block, nested under `totals` or flat on the scope as
 * the daemon sends it; null when neither exists (the whole scope is Unknown).
 */
function liveMetrics(src: unknown): EconomicsMetrics | null {
  if (!isRecord(src)) return null;
  const t = isRecord(src.totals) ? src.totals : "processed_tokens" in src ? src : null;
  if (t === null) return null;
  const c = isRecord(src.cost_by_type) ? src.cost_by_type : {};
  const costs: Record<CostType, number | null> = {
    input: num(c.input),
    cacheRead: num(c.cache_read),
    cacheWrite: num(c.cache_write),
    output: num(c.output),
  };
  const uncached = num(t.uncached_input_tokens);
  const output = num(t.output_tokens);
  const processed = num(t.processed_tokens);
  const unpricedTokens = num(t.unpriced_tokens);
  const rawUnpricedShare = num(t.unpriced_share);
  const rawUnpricedPct = num(t.unpriced_pct);
  const unpricedShare =
    rawUnpricedShare !== null && rawUnpricedShare <= 1
      ? rawUnpricedShare
      : unpricedTokens !== null && processed !== null && processed > 0 && unpricedTokens <= processed
        ? unpricedTokens / processed
        : rawUnpricedPct !== null && rawUnpricedPct <= 100
          ? rawUnpricedPct / 100
          : null;
  const unpricedPct = rawUnpricedPct !== null ? rawUnpricedPct : unpricedShare !== null ? unpricedShare * 100 : null;
  return {
    records: num(t.records),
    unpricedPct,
    unpricedTokens,
    unpricedShare,
    uncachedInputTokens: uncached,
    outputTokens: output,
    processedTokens: processed,
    cacheSavingsUsd: num(t.cache_savings_usd),
    netCacheSavingsUsd: signedNum(t.net_cache_savings_usd),
    cacheMultiplier: num(t.savings_multiplier),
    cachedInputTokens: num(t.cached_input_tokens),
    cacheHitPct: num(t.cache_hit_pct),
    uncachedAndOutputTokens: uncached !== null && output !== null ? uncached + output : null,
    cacheWriteTokens: num(t.cache_write_tokens),
    reasoningTokens: num(t.reasoning_tokens),
    totalCostUsd: num(t.total_cost_usd),
    segments: segmentsOf(costs, sumAll(COST_TYPES.map((k) => costs[k]))),
    providers: liveRows(src.by_provider, "label", processed),
    models: liveRows(src.by_model, "model", processed),
  };
}

/** The daemon's top-level `by_range`; per-provider ranges come from each range's rows. */
function daemonRollups(raw: unknown): TokenEconomicsRollups | null {
  if (!isRecord(raw)) return null;
  const rollups: TokenEconomicsRollups = { byRange: rangeRollups(raw, liveMetrics), byProvider: {} };
  for (const range of RANGE_KEYS) {
    const scope = raw[range];
    if (!isRecord(scope)) continue;
    for (const row of listOf<unknown>(scope.by_provider).filter(isRecord)) {
      const provider = typeof row.provider === "string" ? strictProvider(row.provider) : null;
      if (provider === null) continue;
      const models = listOf<unknown>(scope.by_model).filter((m) => isRecord(m) && m.provider === row.provider);
      const metrics = liveMetrics({ totals: row.totals, by_model: models });
      if (metrics !== null) (rollups.byProvider[provider] ??= {})[range] = metrics;
    }
  }
  return rollups;
}

/**
 * Accepts the raw `token_economics` object, the `{ token_economics }` wrapper from
 * the :8444 live payload, or a `/v1/token-economics` response. Staleness is only
 * enforced when `nowMs` is supplied (then `window.read_at` must be fresh).
 */
export function fromLivePayload(raw: unknown, nowMs?: number, staleAfterMs?: number): TokenEconomics {
  const root = isRecord(raw) && isRecord(raw.token_economics) ? raw.token_economics : raw;
  if (!isRecord(root)) return unavailable("no_data");
  const p = root as LiveTokenEconomicsPayload;
  const m = p.available ? liveMetrics(p) : null;
  if (m === null) return unavailable(p.error ? safeErrorCode(p.error) : "no_data");

  const win = isRecord(p.window) ? p.window : {};
  const readAt = typeof win.read_at === "string" ? win.read_at : null;
  const freshness: Freshness = nowMs === undefined ? "fresh" : computeFreshness(readAt, nowMs, staleAfterMs);
  if (freshness !== "fresh") return { ...unavailable(freshness === "stale" ? "stale" : "unavailable", freshness), available: true };

  const DAY_RE = /^\d{4}-\d{2}-\d{2}$/;
  const since = typeof win.since_day === "string" && DAY_RE.test(win.since_day) ? win.since_day : null;
  const until = typeof win.until_day === "string" && DAY_RE.test(win.until_day) ? win.until_day : null;

  return {
    ...m,
    available: true,
    error: null,
    freshness: "fresh",
    windowLabel: since && until ? `${since} → ${until}` : LIVE_WINDOW_LABEL,
    known: m.processedTokens !== null && m.cacheSavingsUsd !== null && m.cacheHitPct !== null,
    histogramByRange: histogramsByRange(p.buckets_by_range),
    rollups: "rollups" in p
      ? parseRollups(p.rollups, "by_range", "by_provider", liveMetrics)
      : daemonRollups((root as { by_range?: unknown }).by_range),
  };
}

// ---------------------------------------------------------------------------
// Selection: every metric for one time range + provider filter.
// ---------------------------------------------------------------------------

export interface EconomicsSelection {
  metrics: EconomicsMetrics;
  /** Label for the scope the metrics describe. */
  windowLabel: string;
  /** False only for legacy payloads with no rollups, where metrics are the headline window. */
  rangeScoped: boolean;
  /** True when the selected range / provider rollup is missing; every metric is then Unknown. */
  missing: boolean;
  topModel: BreakdownRow | null;
}

function topModelOf(models: BreakdownRow[]): BreakdownRow | null {
  let top: BreakdownRow | null = null;
  for (const m of models) {
    if (m.processedTokens !== null && (top === null || m.processedTokens > (top.processedTokens as number))) top = m;
  }
  return top;
}

function providerRow(key: ProviderKey, m: EconomicsMetrics, whole: number | null): BreakdownRow {
  const share = sharePct(m.processedTokens, whole);
  return {
    name: PROVIDER_LABELS[key],
    provider: key,
    processedTokens: m.processedTokens,
    sharePct: share,
    cacheHitPct: m.cacheHitPct,
    costUsd: m.totalCostUsd,
    barPct: barOf(share),
  };
}

export function selectEconomics(e: TokenEconomics, range: HistogramRange, provider: ProviderFilter): EconomicsSelection {
  const scoped = `${HISTOGRAM_RANGES[range]} · ${PROVIDER_FILTERS[provider]}`;
  const unknown = (): EconomicsSelection => ({
    metrics: emptyMetrics(), windowLabel: scoped, rangeScoped: true, missing: true, topModel: null,
  });

  if (e.rollups === null) {
    if (provider !== "all") return unknown();
    return { metrics: e, windowLabel: e.windowLabel, rangeScoped: false, missing: false, topModel: topModelOf(e.models) };
  }

  const all = e.rollups.byRange[range];
  const base = provider === "all" ? all : e.rollups.byProvider[provider]?.[range];
  if (base === undefined) return unknown();

  let providers = base.providers;
  let models = base.models;
  if (providers.length === 0) {
    // Derive the breakdown from per-provider rollups for this same range; absent providers stay absent.
    const keys = provider === "all" ? PROVIDER_KEYS : [provider];
    const whole = all?.processedTokens ?? null;
    providers = keys
      .flatMap((k) => {
        const pm = e.rollups?.byProvider[k]?.[range];
        return pm ? [providerRow(k, pm, whole)] : [];
      })
      .sort((a, b) => (b.processedTokens ?? -1) - (a.processedTokens ?? -1));
  }
  if (models.length === 0 && provider !== "all" && all) {
    models = all.models.filter((m) => m.provider === provider);
  }
  const metrics = { ...base, providers, models };
  return { metrics, windowLabel: scoped, rangeScoped: true, missing: false, topModel: topModelOf(models) };
}

export interface HistogramSeries {
  key: string;
  label: string;
  className: string;
}

export interface HistogramStack extends HistogramSeries {
  tokens: number;
}

export interface HistogramView {
  buckets: Array<{ startAt: string; total: number; stacks: HistogramStack[] }>;
  series: HistogramSeries[];
  peak: number;
  total: number;
}

const CACHED_SERIES: HistogramSeries = { key: "cached", label: CACHED_SERIES_LABEL, className: "te-hist-cached" };
const UNCACHED_SERIES: HistogramSeries = { key: "uncached", label: UNCACHED_SERIES_LABEL, className: "te-hist-uncached" };
const providerSeries = (k: ProviderKey): HistogramSeries => ({
  key: k, label: PROVIDER_LABELS[k], className: `te-hist-p-${k}`,
});

function cacheStacks(split: CacheSplit): HistogramStack[] {
  return [
    { ...CACHED_SERIES, tokens: split.cachedInput },
    { ...UNCACHED_SERIES, tokens: split.uncachedAndOutput },
  ];
}

/**
 * Histogram for one range + provider filter + stacking mode. Returns null (Unknown) when
 * the range has no buckets, or a provider view is asked of rows that lack provider attribution.
 */
export function selectHistogram(
  e: TokenEconomics,
  range: HistogramRange,
  provider: ProviderFilter,
  mode: HistogramMode,
): HistogramView | null {
  const h = e.histogramByRange[range];
  if (h === undefined) return null;
  if (provider === "all" && mode === "cache") {
    return {
      buckets: h.buckets.map((b) => ({ startAt: b.startAt, total: b.cachedInput + b.uncachedAndOutput, stacks: cacheStacks(b) })),
      series: [CACHED_SERIES, UNCACHED_SERIES],
      peak: h.peak,
      total: h.total,
    };
  }
  if (h.buckets.some((b) => b.byProvider === undefined)) return null;

  const keys = provider === "all" ? PROVIDER_KEYS : [provider];
  const seen = new Set<ProviderKey>();
  const buckets: HistogramView["buckets"] = [];
  let peak = 0;
  let total = 0;
  for (const b of h.buckets) {
    const parts = keys.flatMap((k) => {
      const split = b.byProvider?.[k];
      return split ? [[k, split] as const] : [];
    });
    // A bucket with no rows for the selected provider is unobserved, not zero.
    if (parts.length === 0) continue;
    const stacks =
      mode === "cache"
        ? cacheStacks(parts.reduce(
          (acc, [, s]) => ({ cachedInput: acc.cachedInput + s.cachedInput, uncachedAndOutput: acc.uncachedAndOutput + s.uncachedAndOutput }),
          { cachedInput: 0, uncachedAndOutput: 0 },
        ))
        : parts.map(([k, s]) => {
          seen.add(k);
          return { ...providerSeries(k), tokens: s.cachedInput + s.uncachedAndOutput };
        });
    const bucketTotal = stacks.reduce((a, s) => a + s.tokens, 0);
    peak = Math.max(peak, bucketTotal);
    total += bucketTotal;
    buckets.push({ startAt: b.startAt, total: bucketTotal, stacks });
  }
  if (buckets.length === 0) return null;
  const series = mode === "cache" ? [CACHED_SERIES, UNCACHED_SERIES] : PROVIDER_KEYS.filter((k) => seen.has(k)).map(providerSeries);
  return { buckets, series, peak, total };
}
