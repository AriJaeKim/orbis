import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { fromLivePayload } from "./tokenEconomicsModel";
import { TokenEconomicsCard, TokenEconomicsControls } from "./TokenEconomicsCard";
import {
  computeFreshness,
  computeNetCacheSavingsUsd,
  computeTokenEconomics,
  formatMultiplier,
  formatSignedUsd,
  formatTokens,
  HISTOGRAM_RANGES,
  lookupVersionedRateCard,
  OPUS_5_5_STANDARD_RATE_CARD,
  priceUsageSegment,
  priceUsageSegments,
  PROVIDER_FILTERS,
  selectEconomics,
  selectHistogram,
  type HistogramRange,
  type RateCard,
  type TokenCounts,
  type TokenEconomicsInput,
  type UsageSegmentInput,
  type VersionedRateCardEntry,
} from "./tokenEconomicsModel";

const NOW = Date.parse("2026-12-07T12:00:00Z");
const rates: RateCard = { input: 3, cacheRead: 0.3, cacheWrite: 3.75, output: 15 };
const tokens: TokenCounts = { input: 1_000_000, cacheRead: 9_000_000, cacheWrite: 500_000, output: 200_000, reasoning: 50_000 };

function make(over: Partial<TokenEconomicsInput> = {}): TokenEconomicsInput {
  return {
    snapshotAt: "2026-12-07T11:59:00Z",
    nowMs: NOW,
    tokens,
    rates,
    providers: [
      { name: "Anthropic", tokens, rates },
      { name: "OpenAI", tokens: { ...tokens, cacheRead: 1_000_000 }, rates },
    ],
    models: [{ name: "claude-opus", tokens, rates }],
    ...over,
  };
}

describe("computeTokenEconomics", () => {
  it("reports the same hit rate as the daemon for the same turn", () => {
    // 20 uncached, 60 read, 20 written: the daemon reports 60% for this turn.
    const turn: TokenCounts = { input: 20, cacheRead: 60, cacheWrite: 20, output: 40, reasoning: 10 };
    const e = computeTokenEconomics(make({ tokens: turn }));
    expect(e.cacheHitPct).toBe(60);
  });

  it("computes KPIs for fresh telemetry", () => {
    const e = computeTokenEconomics(make());
    expect(e.known).toBe(true);
    expect(e.processedTokens).toBe(10_700_000);
    expect(e.cachedInputTokens).toBe(9_000_000);
    expect(e.cacheHitPct).toBeCloseTo((9 / 10.5) * 100, 5);
    expect(e.uncachedAndOutputTokens).toBe(1_200_000);
    expect(e.cacheSavingsUsd).toBeCloseTo(9 * 2.7, 5);
    // cost = 3 + 2.7 + 1.875 + 3 = 10.575
    expect(e.totalCostUsd).toBeCloseTo(10.575, 5);
    expect(e.cacheMultiplier).toBeCloseTo(24.3 / 10.575, 5);
    expect(e.segments.reduce((a, s) => a + (s.pct ?? 0), 0)).toBeCloseTo(100, 5);
  });

  it("sorts breakdown rows by tokens", () => {
    const e = computeTokenEconomics(make());
    expect(e.providers.map((r) => r.name)).toEqual(["Anthropic", "OpenAI"]);
    expect(e.providers[0].barPct).toBeCloseTo(100, 5);
  });

  it("fails closed when stale", () => {
    const e = computeTokenEconomics(make({ snapshotAt: "2026-12-07T10:00:00Z" }));
    expect(e.freshness).toBe("stale");
    expect(e.known).toBe(false);
    expect(e.processedTokens).toBeNull();
    expect(e.cacheHitPct).toBeNull();
    expect(e.providers[0].costUsd).toBeNull();
  });

  it("fails closed with no snapshot, bad timestamp, or future timestamp", () => {
    expect(computeFreshness(null, NOW)).toBe("unknown");
    expect(computeFreshness("garbage", NOW)).toBe("unknown");
    expect(computeFreshness("2027-01-01T00:00:00Z", NOW)).toBe("stale");
  });

  it("keeps a missing component Unknown instead of 0", () => {
    const e = computeTokenEconomics(make({ tokens: { ...tokens, cacheRead: null } }));
    expect(e.processedTokens).toBeNull();
    expect(e.cacheHitPct).toBeNull();
    expect(e.cacheSavingsUsd).toBeNull();
    expect(e.cacheMultiplier).toBeNull();
    expect(e.known).toBe(false);
  });

  it("treats a known zero cache read as 0%, distinct from unknown", () => {
    const e = computeTokenEconomics(make({ tokens: { ...tokens, cacheRead: 0 } }));
    expect(e.cacheHitPct).toBe(0);
    expect(e.cacheSavingsUsd).toBe(0);
  });

  it("rejects negative and non-finite values", () => {
    const e = computeTokenEconomics(make({ tokens: { ...tokens, output: -1 } }));
    expect(e.processedTokens).toBeNull();
    const f = computeTokenEconomics(make({ rates: { ...rates, input: Number.NaN } }));
    expect(f.cacheSavingsUsd).toBeNull();
  });

  it("formats values", () => {
    expect(formatTokens(null)).toBe("Unknown");
    expect(formatTokens(1_500_000)).toBe("1.5M");
    expect(formatMultiplier(3.456)).toBe("3.5x");
    expect(formatMultiplier(3)).toBe("3x");
  });
});

describe("TokenEconomicsCard", () => {
  it("renders KPIs, cost bar, and breakdowns with ARIA", () => {
    const html = renderToStaticMarkup(<TokenEconomicsCard input={make()} />);
    expect(html).toContain('aria-labelledby="te-heading"');
    for (const label of ["Processed Tokens", "Cache Savings", "Cached Input", "Uncached &amp; Output"]) {
      expect(html).toContain(label);
    }
    expect(html).toContain("$24.30");
    expect(html).toContain("write ·");
    expect(html).toContain("reasoning");
    expect(html).toContain("API-Equiv Cost Breakdown");
    for (const l of ["Input", "Cache read", "Cache write", "Output"]) expect(html).toContain(l);
    expect(html).toContain("By Provider");
    expect(html).toContain("Top Models");
    expect(html).toContain('role="img"');
    expect(html).not.toContain('role="alert"');
  });

  it("shows Unknown, a banner, and no zeros when stale", () => {
    const html = renderToStaticMarkup(<TokenEconomicsCard input={make({ snapshotAt: null })} />);
    expect(html).toContain('role="alert"');
    expect(html).toContain("Unknown, not zero");
    expect(html).toContain('data-unknown="true"');
    expect(html).not.toContain("0.0%");
    expect(html).not.toContain("$0.00");
    expect(html).toContain("Cost by type: Unknown");
  });

  it("handles empty breakdowns", () => {
    const html = renderToStaticMarkup(<TokenEconomicsCard input={make({ providers: [], models: [] })} />);
    expect(html).toContain("No provider buckets");
  });
});

const LIVE = {
  available: true,
  window: { since_day: "2026-12-01", until_day: "2026-12-07", read_at: "2026-12-07T11:59:00Z" },
  totals: {
    processed_tokens: 1_234_000_000, cached_input_tokens: 900_000_000, uncached_input_tokens: 100_000_000,
    cache_write_tokens: 50_000_000, output_tokens: 20_000_000, reasoning_tokens: 5_000,
    cache_hit_pct: 90, total_cost_usd: 1234.5, cache_savings_usd: 4321.1, savings_multiplier: 3.5,
    unpriced_pct: 0.4, records: 12345,
  },
  cost_by_type: { input: 100, cache_read: 200, cache_write: 300, output: 400 },
  by_provider: [{ provider: "claude", label: "Claude Code", tokens: 1_000_000, share_pct: 80, cost_usd: 10, cache_hit_pct: 91.2 }],
  by_model: [{ model: "claude-opus", provider: "claude", tokens: 500_000, share_pct: 40, cost_usd: 5, cache_hit_pct: 90 }],
};

describe("live :8444 payload", () => {
  it("renders the live labels and values 1:1", () => {
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={{ token_economics: LIVE }} />);
    for (const t of ["Processed Tokens", "12,345 turns", "$4,321.10", "3.5x raw cost", "90.0% of observed input",
      "100.0M / 20.0M", "50.0M write · 5.0K reasoning", "90.0% hit", "$4,321.10 saved",
      "2026-12-01 → 2026-12-07 · 1.23B processed · $1,234.50 raw equiv · 0.4% unpriced",
      "API-Equiv Cost Breakdown", "Input $100.00", "Cache read $200.00", "Claude Code", "80.0%", "91.2% hit", "claude-opus"]) {
      expect(html).toContain(t);
    }
  });

  it("accepts the bare object and /v1 shape the same way", () => {
    const a = fromLivePayload(LIVE);
    expect(fromLivePayload({ token_economics: LIVE })).toEqual(a);
    expect(a.known).toBe(true);
    expect(a.segments.map((s) => s.pct)).toEqual([10, 20, 30, 40]);
  });

  it("keeps missing fields Unknown, never 0", () => {
    const e = fromLivePayload({ ...LIVE, totals: { ...LIVE.totals, cache_hit_pct: null, cache_savings_usd: undefined } });
    expect(e.cacheHitPct).toBeNull();
    expect(e.cacheSavingsUsd).toBeNull();
    expect(e.known).toBe(false);
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={LIVE as never} nowMs={Date.parse("2026-12-07T12:00:00Z")} />);
    expect(html).toContain("write ·");
  });

  it("shows unavailable with the error code and fails closed when stale", () => {
    const u = renderToStaticMarkup(<TokenEconomicsCard payload={{ token_economics: { available: false, error: "usage_summary_missing" } }} />);
    expect(u).toContain("unavailable (no_data)");
    expect(u).not.toContain("$0.00");
    const stale = fromLivePayload(LIVE, Date.parse("2026-12-08T12:00:00Z"));
    expect(stale.processedTokens).toBeNull();
    expect(stale.freshness).toBe("stale");
    expect(renderToStaticMarkup(<TokenEconomicsCard payload={null} />)).toContain("Unavailable");
  });

  it("allowlists provider classes and never renders raw server error text", () => {
    const html = renderToStaticMarkup(
      <TokenEconomicsCard
        payload={{
          available: true,
          totals: { processed_tokens: 10, cache_savings_usd: 1, cache_hit_pct: 50 },
          by_provider: [{ provider: 'x" onclick="evil', label: "<img src=x>", tokens: 5, share_pct: 50 }],
        }}
      />,
    );
    expect(html).toContain("te-p-other");
    expect(html).not.toContain("onclick");
    expect(html).not.toContain("<img");
    const err = renderToStaticMarkup(
      <TokenEconomicsCard payload={{ available: false, error: "<script>alert(1)</script> secret path C:/x" }} />,
    );
    expect(err).not.toContain("<script>");
    expect(err).toContain("unavailable (error)");
  });
});

const BUCKET = {
  start_at: "2026-12-07T09:00:00Z",
  cached_input_tokens: 60,
  uncached_input_tokens: 25,
  output_tokens: 15,
};

describe("token histogram", () => {
  it.each(["24h", "3d", "7d", "30d", "all"] as const)("uses only buckets supplied for %s", (range) => {
    const histogram = fromLivePayload({ token_economics: { ...LIVE, buckets_by_range: { [range]: [BUCKET] } } });
    expect(histogram.histogramByRange).toEqual({
      [range]: {
        buckets: [{ startAt: "2026-12-07T09:00:00.000Z", cachedInput: 60, uncachedAndOutput: 40 }],
        peak: 100,
        total: 100,
      },
    });
  });

  it("merges rows for the same UTC start and orders observed buckets chronologically", () => {
    const day = { ...BUCKET, start_at: "2026-12-03", cached_input_tokens: 0 };
    const duplicate = { ...BUCKET, start_at: "2026-12-07T09:00:00.0Z", output_tokens: 5 };
    const histogram = fromLivePayload({ ...LIVE, buckets_by_range: { "7d": [BUCKET, day, duplicate] } });
    expect(histogram.histogramByRange["7d"]).toEqual({
      buckets: [
        { startAt: "2026-12-03T00:00:00.000Z", cachedInput: 0, uncachedAndOutput: 40 },
        { startAt: "2026-12-07T09:00:00.000Z", cachedInput: 120, uncachedAndOutput: 70 },
      ],
      peak: 190,
      total: 230,
    });
  });

  it("renders five range buttons, the 7d default, proportional stacks, and accessible counts", () => {
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={{ ...LIVE, buckets_by_range: { "7d": [BUCKET] } }} />);
    for (const label of ["24hr", "3d", "7d", "30d", "All Time"]) {
      expect(html).toContain(`aria-pressed="${label === "7d"}">${label}</button>`);
    }
    expect(html).toContain("Peak 100 · Total 100 tokens");
    const tooltip = "2026-12-07T09:00:00.000Z: Cached Input 60 tokens; Uncached + Output 40 tokens";
    expect(html).toContain(`role="img" aria-label="${tooltip}" title="${tooltip}" tabindex="0"`);
    expect(html).toContain('class="te-hist-cached" style="height:60%"');
    expect(html).toContain('class="te-hist-uncached" style="height:40%"');
  });

  it.each([
    ["missing", undefined],
    ["empty", []],
    ["not an array", {}],
    ["mixed valid and invalid rows", [BUCKET, { ...BUCKET, output_tokens: null }]],
    ["impossible date", [{ ...BUCKET, start_at: "2026-02-30" }]],
    ["fractional count", [{ ...BUCKET, output_tokens: 14.5, uncached_input_tokens: 25.5 }]],
    ["unsafe sum", [{ ...BUCKET, output_tokens: Number.MAX_SAFE_INTEGER }]],
  ])("fails closed for %s buckets while keeping other ranges", (_case, rows) => {
    const raw = { ...LIVE, buckets_by_range: { "7d": rows, "3d": [BUCKET] } };
    const histogram = fromLivePayload(raw).histogramByRange;
    expect(histogram["7d"]).toBeUndefined();
    expect(histogram["3d"]?.total).toBe(100);
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={raw as typeof LIVE} />);
    expect(html).toContain("No bucket data for 7d");
    expect(html).not.toContain('class="te-hist-bar"');
    expect(html).not.toContain("Peak 0");
  });

  it("honors freshness and distinguishes explicit zero buckets from missing data", () => {
    const zero = { ...BUCKET, cached_input_tokens: 0, uncached_input_tokens: 0, output_tokens: 0 };
    const input = make({ bucketsByRange: { "7d": [zero] } });
    expect(computeTokenEconomics(input).histogramByRange["7d"]?.total).toBe(0);
    expect(computeTokenEconomics({ ...input, snapshotAt: null }).histogramByRange).toEqual({});
    const payload = { ...LIVE, buckets_by_range: { "7d": [BUCKET] } };
    expect(renderToStaticMarkup(<TokenEconomicsCard payload={payload} nowMs={NOW + 86_400_000} />))
      .toContain("No bucket data for 7d");
  });
});

// ---------------------------------------------------------------------------
// Time range + provider filter rollups.
// ---------------------------------------------------------------------------

const RANGE_KEYS = Object.keys(HISTOGRAM_RANGES) as HistogramRange[];

function liveRollup(k: number, model: string, provider = "claude") {
  return {
    totals: {
      processed_tokens: k * 1_000_000, cached_input_tokens: k * 600_000, uncached_input_tokens: k * 200_000,
      cache_write_tokens: k * 50_000, output_tokens: k * 150_000, reasoning_tokens: k * 1_000,
      cache_hit_pct: 75, total_cost_usd: k * 5, cache_savings_usd: k * 10, savings_multiplier: 2, records: k * 100,
    },
    cost_by_type: { input: k, cache_read: k, cache_write: k, output: 2 * k },
    by_model: [
      { model: `${model}-small`, provider, tokens: k * 100_000, share_pct: 10 },
      { model, provider, tokens: k * 900_000, share_pct: 90 },
    ],
  };
}

const ROLLUPS = {
  by_range: Object.fromEntries(RANGE_KEYS.map((r, i) => [r, liveRollup(i + 1, `model-${r}`)])),
  by_provider: {
    claude: { "24h": { ...liveRollup(0.7, "claude-sonnet"), by_model: undefined } },
    codex: { "24h": { ...liveRollup(0.3, "gpt-codex", "codex") } },
    evil: { "24h": liveRollup(9, "evil") },
    other: { "24h": liveRollup(9, "other") },
  },
};
const WITH_ROLLUPS = { ...LIVE, rollups: ROLLUPS };

function kpi(html: string, id: string): { value: string; sub: string } {
  const m = html.match(
    new RegExp(`data-testid="te-kpi-${id}"><div[^>]*>[^<]*</div><div[^>]*>([^<]*)</div><div[^>]*>([^<]*)</div>`),
  );
  expect(m, `kpi ${id}`).not.toBeNull();
  return { value: m![1], sub: m![2] };
}

function section(html: string, from: string, to: string): string {
  const start = html.indexOf(from);
  expect(start).toBeGreaterThanOrEqual(0);
  const end = html.indexOf(to, start);
  return html.slice(start, end < 0 ? undefined : end);
}

describe("time range rollups", () => {
  it.each(RANGE_KEYS.map((r, i) => [r, i + 1] as const))("drives all six KPIs for %s", (range, k) => {
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={WITH_ROLLUPS} defaultRange={range} />);
    expect(kpi(html, "processed")).toEqual({ value: `${k}.0M`, sub: `${k * 100} turns` });
    expect(kpi(html, "savings").value).toBe(`$${k * 10}.00`);
    expect(kpi(html, "cached")).toEqual({ value: formatTokens(k * 600_000), sub: "75.0% of observed input" });
    expect(kpi(html, "uncached").value).toBe(`${formatTokens(k * 200_000)} / ${formatTokens(k * 150_000)}`);
    expect(kpi(html, "top-model")).toEqual({ value: `model-${range}`, sub: `${formatTokens(k * 900_000)} · 90.0%` });
    // By Provider is derived from per-provider rollups, which only exist for 24h.
    const providers = section(html, 'data-testid="te-by-provider"', 'data-testid="te-top-models"');
    if (range === "24h") {
      expect(providers).toContain("Claude");
      expect(providers).toContain("70.0%");
      expect(providers).toContain("Codex");
      expect(providers).not.toContain("Evil");
      expect(providers.indexOf("Claude")).toBeLessThan(providers.indexOf("Codex"));
    } else {
      expect(providers).toContain("No provider buckets");
    }
    expect(html).toContain(`${HISTOGRAM_RANGES[range]} · All · `);
    expect(html).toContain(`aria-pressed="true">${HISTOGRAM_RANGES[range]}</button>`);
    expect(html).not.toContain('data-testid="te-scope"');
    // Cost breakdown follows the range too.
    expect(html).toContain(`Output $${2 * k}.00`);
  });

  it("selectEconomics changes every metric between ranges", () => {
    const e = fromLivePayload(WITH_ROLLUPS);
    const day = selectEconomics(e, "24h", "all");
    const month = selectEconomics(e, "30d", "all");
    for (const key of ["processedTokens", "cacheSavingsUsd", "cachedInputTokens", "uncachedAndOutputTokens"] as const) {
      expect(day.metrics[key]).not.toBeNull();
      expect(month.metrics[key]).toBe((day.metrics[key] as number) * 4);
    }
    expect(day.topModel?.name).toBe("model-24h");
    expect(month.topModel?.name).toBe("model-30d");
    expect(day.metrics.providers.map((p) => p.provider)).toEqual(["claude", "codex"]);
    expect(month.metrics.providers).toEqual([]);
  });

  it("uses an explicit by_provider list over derived rows", () => {
    const rollups = { by_range: { "7d": { ...liveRollup(1, "m"), by_provider: [{ provider: "gemini", label: "Gemini CLI", tokens: 5, share_pct: 100 }] } } };
    const sel = selectEconomics(fromLivePayload({ ...LIVE, rollups }), "7d", "all");
    expect(sel.metrics.providers.map((p) => p.name)).toEqual(["Gemini CLI"]);
  });

  it("fails closed when the selected range rollup is missing or invalid", () => {
    const rollups = { by_range: { "24h": { cost_by_type: {} }, "3d": "junk", "7d": liveRollup(1, "m") } };
    const e = fromLivePayload({ ...LIVE, rollups });
    expect(Object.keys(e.rollups!.byRange)).toEqual(["7d"]);
    for (const range of ["24h", "3d", "30d", "all"] as const) {
      const sel = selectEconomics(e, range, "all");
      expect(sel.missing).toBe(true);
      expect(sel.metrics.processedTokens).toBeNull();
      expect(sel.topModel).toBeNull();
      const html = renderToStaticMarkup(<TokenEconomicsCard payload={{ ...LIVE, rollups } as never} defaultRange={range} />);
      expect(html).toContain(`No ${HISTOGRAM_RANGES[range]} · All rollup reported. Values are Unknown, not zero.`);
      for (const id of ["processed", "savings", "cached", "top-model"]) expect(kpi(html, id).value).toBe("Unknown");
      expect(kpi(html, "uncached").value).toBe("Unknown / Unknown");
      expect(html).not.toContain("$0.00");
      expect(html).not.toContain("0.0%");
      expect(html).not.toContain("1.23B");
    }
  });

  it("keeps a malformed field Unknown inside an otherwise valid rollup", () => {
    const bad = liveRollup(1, "m");
    const rollups = { by_range: { "7d": { ...bad, totals: { ...bad.totals, cache_savings_usd: -1, cached_input_tokens: "9" } } } };
    const sel = selectEconomics(fromLivePayload({ ...LIVE, rollups }), "7d", "all");
    expect(sel.metrics.cacheSavingsUsd).toBeNull();
    expect(sel.metrics.cachedInputTokens).toBeNull();
    expect(sel.metrics.processedTokens).toBe(1_000_000);
  });

  it("treats a non-object rollups field as reported-but-empty", () => {
    const e = fromLivePayload({ ...LIVE, rollups: "nope" });
    expect(e.rollups).toEqual({ byRange: {}, byProvider: {} });
    expect(selectEconomics(e, "7d", "all").missing).toBe(true);
  });

  it("falls back to the labelled headline window only for legacy payloads with no rollups", () => {
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={LIVE} defaultRange="24h" />);
    expect(html).toContain("Range totals not reported; metrics show 2026-12-01 → 2026-12-07.");
    expect(kpi(html, "processed").value).toBe("1.23B");
    expect(kpi(html, "top-model").value).toBe("claude-opus");
    const claude = renderToStaticMarkup(<TokenEconomicsCard payload={LIVE} defaultProvider="claude" />);
    expect(claude).toContain("No 7d · Claude rollup reported");
    expect(kpi(claude, "processed").value).toBe("Unknown");
    expect(claude).not.toContain("1.23B");
  });
});

describe("provider filter", () => {
  it("renders All plus the five provider pills with All pressed by default", () => {
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={WITH_ROLLUPS} />);
    expect(html).toContain('aria-label="Provider filter"');
    for (const label of ["All", "Claude", "Codex", "Gemini", "Bonsai", "Ollama"]) {
      expect(html).toContain(`aria-pressed="${label === "All"}">${label}</button>`);
    }
    expect(html).toContain("Volume:");
    expect(html).toContain('aria-pressed="true">Cache</button>');
    expect(html).toContain('aria-pressed="false">Provider</button>');
  });

  it("scopes every KPI to the selected provider and range", () => {
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={WITH_ROLLUPS} defaultRange="24h" defaultProvider="claude" />);
    expect(kpi(html, "processed").value).toBe("700.0K");
    expect(kpi(html, "savings").value).toBe("$7.00");
    expect(kpi(html, "cached").value).toBe("420.0K");
    expect(kpi(html, "uncached").value).toBe("140.0K / 105.0K");
    // Claude's rollup has no by_model, so top model comes from the range's provider-tagged models.
    expect(kpi(html, "top-model").value).toBe("model-24h");
    const providers = section(html, 'data-testid="te-by-provider"', 'data-testid="te-top-models"');
    expect(providers).toContain("Claude");
    expect(providers).toContain("70.0%");
    expect(providers).not.toContain("Codex");
    expect(html).toContain("24hr · Claude · 700.0K processed");
    expect(html).toContain('aria-pressed="true">Claude</button>');
  });

  it("uses the provider's own models when its rollup reports them", () => {
    const sel = selectEconomics(fromLivePayload(WITH_ROLLUPS), "24h", "codex");
    expect(sel.topModel?.name).toBe("gpt-codex");
    expect(sel.metrics.processedTokens).toBe(300_000);
  });

  it.each(["gemini", "bonsai", "ollama"] as const)("fails closed for %s with no rollup", (provider) => {
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={WITH_ROLLUPS} defaultRange="24h" defaultProvider={provider} />);
    expect(html).toContain(`No 24hr · ${PROVIDER_FILTERS[provider]} rollup reported. Values are Unknown, not zero.`);
    expect(kpi(html, "processed").value).toBe("Unknown");
    expect(kpi(html, "top-model").value).toBe("Unknown");
    expect(html).toContain("No provider buckets");
    expect(html).not.toContain("$0.00");
  });

  it("ignores rollup keys outside the provider allowlist", () => {
    const e = fromLivePayload(WITH_ROLLUPS);
    expect(Object.keys(e.rollups!.byProvider).sort()).toEqual(["claude", "codex"]);
  });

  it("wires every pill to its setter", () => {
    const calls: string[] = [];
    const tree = TokenEconomicsControls({
      range: "7d", provider: "all", mode: "cache",
      setRange: (r) => calls.push(`range:${r}`),
      setProvider: (p) => calls.push(`provider:${p}`),
      setMode: (m) => calls.push(`mode:${m}`),
    });
    const buttons: Array<{ props: { onClick: () => void } }> = [];
    const walk = (node: unknown): void => {
      if (Array.isArray(node)) return node.forEach(walk);
      if (!node || typeof node !== "object" || !("props" in node)) return;
      const el = node as { type: unknown; props: Record<string, unknown> };
      if (typeof el.type === "function") return walk((el.type as (p: unknown) => unknown)(el.props));
      if (el.type === "button") buttons.push(el as never);
      walk(el.props.children);
    };
    walk(tree);
    expect(buttons).toHaveLength(5 + 6 + 2);
    buttons.forEach((b) => b.props.onClick());
    expect(calls).toEqual([
      ...RANGE_KEYS.map((r) => `range:${r}`),
      ...Object.keys(PROVIDER_FILTERS).map((p) => `provider:${p}`),
      "mode:cache", "mode:provider",
    ]);
  });
});

describe("typed input rollups", () => {
  const dayTokens: TokenCounts = { input: 100_000, cacheRead: 900_000, cacheWrite: 0, output: 50_000, reasoning: 0 };
  const rollups = {
    byRange: { "24h": { tokens: dayTokens, records: 7, models: [{ name: "claude-opus", provider: "claude", tokens: dayTokens, rates }] } },
    byProvider: { claude: { "24h": { tokens: dayTokens } } },
  };

  it("computes range and provider metrics from counts and rates", () => {
    const e = computeTokenEconomics(make({ rollups }));
    const sel = selectEconomics(e, "24h", "all");
    expect(sel.metrics.processedTokens).toBe(1_050_000);
    expect(sel.metrics.cacheSavingsUsd).toBeCloseTo(0.9 * 2.7, 5);
    expect(sel.metrics.records).toBe(7);
    expect(sel.topModel?.name).toBe("claude-opus");
    expect(sel.metrics.providers).toEqual([expect.objectContaining({ provider: "claude", sharePct: 100 })]);
    expect(selectEconomics(e, "24h", "claude").metrics.cachedInputTokens).toBe(900_000);
    expect(selectEconomics(e, "7d", "all").missing).toBe(true);
  });

  it("drops every rollup when telemetry is stale", () => {
    const e = computeTokenEconomics(make({ rollups, snapshotAt: null }));
    expect(e.rollups).toEqual({ byRange: {}, byProvider: {} });
    expect(selectEconomics(e, "24h", "all").metrics.processedTokens).toBeNull();
  });
});

const PBUCKET = (start: string, provider: string, cached: number, uncached: number) =>
  ({ start_at: start, provider, cached_input_tokens: cached, uncached_input_tokens: uncached, output_tokens: 0 });

describe("token volume by provider", () => {
  const rows = [
    PBUCKET("2026-12-06", "claude", 50, 10),
    PBUCKET("2026-12-06", "codex", 20, 20),
    PBUCKET("2026-12-07", "codex", 5, 5),
    PBUCKET("2026-12-07", "ollama", 0, 30),
  ];
  const payload = { ...LIVE, buckets_by_range: { "7d": rows } };

  it("stacks one series per provider in a stable order", () => {
    const view = selectHistogram(fromLivePayload(payload), "7d", "all", "provider")!;
    expect(view.series.map((s) => s.key)).toEqual(["claude", "codex", "ollama"]);
    expect(view.buckets).toEqual([
      { startAt: "2026-12-06T00:00:00.000Z", total: 100, stacks: [
        expect.objectContaining({ key: "claude", tokens: 60 }), expect.objectContaining({ key: "codex", tokens: 40 })] },
      { startAt: "2026-12-07T00:00:00.000Z", total: 40, stacks: [
        expect.objectContaining({ key: "codex", tokens: 10 }), expect.objectContaining({ key: "ollama", tokens: 30 })] },
    ]);
    expect(view.peak).toBe(100);
    expect(view.total).toBe(140);
  });

  it("renders the provider-stacked histogram with legend and accessible labels", () => {
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={payload} defaultMode="provider" />);
    expect(html).toContain("Token Volume by Provider");
    expect(html).toContain('aria-pressed="true">Provider</button>');
    expect(html).toContain('class="te-hist-p-claude" style="height:60%"');
    expect(html).toContain('class="te-hist-p-codex" style="height:40%"');
    expect(html).toContain("2026-12-06T00:00:00.000Z: Claude 60 tokens; Codex 40 tokens");
    for (const l of ["Claude", "Codex", "Ollama"]) expect(html).toContain(`aria-hidden="true"></span>${l}</li>`);
    expect(html).not.toContain('class="te-hist-cached"');
  });

  it("filters the cache split to one provider and skips its unobserved buckets", () => {
    const e = fromLivePayload(payload);
    const claude = selectHistogram(e, "7d", "claude", "cache")!;
    expect(claude.buckets).toEqual([{ startAt: "2026-12-06T00:00:00.000Z", total: 60, stacks: [
      expect.objectContaining({ key: "cached", tokens: 50 }), expect.objectContaining({ key: "uncached", tokens: 10 })] }]);
    expect(selectHistogram(e, "7d", "codex", "provider")!.total).toBe(50);
    expect(selectHistogram(e, "7d", "gemini", "cache")).toBeNull();
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={payload} defaultProvider="gemini" />);
    expect(html).toContain("No per-provider bucket data for 7d · Gemini");
  });

  it("keeps the all-provider cache split identical to the unfiltered histogram", () => {
    const view = selectHistogram(fromLivePayload(payload), "7d", "all", "cache")!;
    expect(view.buckets.map((b) => b.stacks.map((s) => s.tokens))).toEqual([[70, 30], [5, 35]]);
  });

  it.each([
    ["no provider on any row", [BUCKET]],
    ["provider on some rows only", [PBUCKET("2026-12-06", "claude", 1, 1), { ...BUCKET, start_at: "2026-12-07" }]],
  ])("fails closed for provider views when %s", (_case, bucketRows) => {
    const raw = { ...LIVE, buckets_by_range: { "7d": bucketRows } };
    const e = fromLivePayload(raw);
    expect(selectHistogram(e, "7d", "all", "cache")).not.toBeNull();
    expect(selectHistogram(e, "7d", "all", "provider")).toBeNull();
    expect(selectHistogram(e, "7d", "claude", "cache")).toBeNull();
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={raw as typeof LIVE} defaultMode="provider" />);
    expect(html).toContain("No per-provider bucket data for 7d");
    expect(html).not.toContain("Peak 0");
  });

  it("rejects the whole range when a provider field is not a string", () => {
    const e = fromLivePayload({ ...LIVE, buckets_by_range: { "7d": [{ ...PBUCKET("2026-12-06", "claude", 1, 1), provider: 5 as never }] } });
    expect(e.histogramByRange["7d"]).toBeUndefined();
  });

  it("maps unknown provider strings to the safe other class", () => {
    const e = fromLivePayload({ ...LIVE, buckets_by_range: { "7d": [PBUCKET("2026-12-06", 'x" onclick="y', 1, 1)] } });
    const html = renderToStaticMarkup(<TokenEconomicsCard payload={{ ...LIVE, buckets_by_range: { "7d": [PBUCKET("2026-12-06", 'x" onclick="y', 1, 1)] } } as typeof LIVE} defaultMode="provider" />);
    expect(selectHistogram(e, "7d", "all", "provider")!.series.map((s) => s.className)).toEqual(["te-hist-p-other"]);
    expect(html).not.toContain("onclick");
  });

  it("returns no histogram for any selection when data is stale", () => {
    const e = fromLivePayload(payload, NOW + 86_400_000);
    for (const mode of ["cache", "provider"] as const) expect(selectHistogram(e, "7d", "all", mode)).toBeNull();
  });
});

// ---------------------------------------------------------------------------
// Versioned-rate BYOK token economics (effective-date tariff pricing).
// ---------------------------------------------------------------------------

describe("versioned-rate BYOK token economics", () => {
  const T0 = Date.parse("2026-01-01T00:00:00Z");
  const T1 = Date.parse("2026-06-01T00:00:00Z");
  const T2 = Date.parse("2026-11-01T00:00:00Z");
  const zeroOthers = { cacheRead: 0, cacheWrite: 0, output: 0, reasoning: 0 };

  it("prices three 1M-input segments at $1/1M (t0), $3/1M (t1), and unknown rate with $4.00 subtotal, 1/3 unpriced, 0 repricing on $5/1M (t2), and exact 3M token preservation", () => {
    const baseCatalog: VersionedRateCardEntry[] = [
      {
        provider: "openai",
        model: "gpt-byok",
        service_tier: "standard",
        effective_from_utc_ms: T0,
        rates: { input: 1, cacheRead: 0.1, cacheWrite: 1, output: 4 },
      },
      {
        provider: "openai",
        model: "gpt-byok",
        service_tier: "standard",
        effective_from_utc_ms: T1,
        rates: { input: 3, cacheRead: 0.3, cacheWrite: 3, output: 12 },
      },
    ];

    const segments: UsageSegmentInput[] = [
      {
        timestamp_utc_ms: T0 + 3_600_000,
        provider: "openai",
        model: "gpt-byok",
        service_tier: "standard",
        tokens: { input: 1_000_000, ...zeroOthers },
      },
      {
        timestamp_utc_ms: T1 + 3_600_000,
        provider: "openai",
        model: "gpt-byok",
        service_tier: "standard",
        tokens: { input: 1_000_000, ...zeroOthers },
      },
      {
        timestamp_utc_ms: T1 + 7_200_000,
        provider: "openai",
        model: "unlisted-model",
        service_tier: "standard",
        tokens: { input: 1_000_000, ...zeroOthers },
      },
    ];

    const before = priceUsageSegments(segments, baseCatalog);
    expect(before.priced_subtotal_usd).toBeCloseTo(4.0, 10);
    expect(before.total_tokens).toBe(3_000_000);
    expect(before.tokens.input).toBe(3_000_000);
    expect(before.priced_tokens).toBe(2_000_000);
    expect(before.unpriced_tokens).toBe(1_000_000);
    expect(before.unpriced_share).toBeCloseTo(1 / 3, 10);
    expect(before.unpriced_pct).toBeCloseTo((1 / 3) * 100, 10);
    expect(before.segments[0].cost_usd).toBeCloseTo(1.0, 10);
    expect(before.segments[0].applied_rate_effective_from_utc_ms).toBe(T0);
    expect(before.segments[1].cost_usd).toBeCloseTo(3.0, 10);
    expect(before.segments[1].applied_rate_effective_from_utc_ms).toBe(T1);
    expect(before.segments[2].cost_usd).toBeNull();
    expect(before.segments[2].cost_source).toBe("unpriced");

    // Adding a newer $5/1M revision at t2 must cause 0 repricing of earlier segments.
    const revisedCatalog: VersionedRateCardEntry[] = [
      ...baseCatalog,
      {
        provider: "openai",
        model: "gpt-byok",
        service_tier: "standard",
        effective_from_utc_ms: T2,
        rates: { input: 5, cacheRead: 0.5, cacheWrite: 5, output: 20 },
      },
    ];
    const after = priceUsageSegments(segments, revisedCatalog);
    const repricedCount = after.segments.filter(
      (s, i) =>
        s.cost_usd !== before.segments[i].cost_usd ||
        s.applied_rate_effective_from_utc_ms !== before.segments[i].applied_rate_effective_from_utc_ms,
    ).length;
    expect(repricedCount).toBe(0);
    expect(after.priced_subtotal_usd).toBeCloseTo(4.0, 10);
    expect(after.tokens.input).toBe(3_000_000);
    expect(after.unpriced_tokens).toBe(1_000_000);
    expect(after.unpriced_share).toBeCloseTo(1 / 3, 10);

    // Confirm the same invariants through computeTokenEconomics.
    const econ = computeTokenEconomics(make({ usageSegments: segments, rateCatalog: revisedCatalog, providers: [], models: [] }));
    expect(econ.totalCostUsd).toBeCloseTo(4.0, 10);
    expect(econ.uncachedInputTokens).toBe(3_000_000);
    expect(econ.processedTokens).toBe(3_000_000);
    expect(econ.unpricedTokens).toBe(1_000_000);
    expect(econ.unpricedShare).toBeCloseTo(1 / 3, 10);
    expect(econ.unpricedPct).toBeCloseTo((1 / 3) * 100, 10);
  });

  it("keys tariffs strictly by (provider, model, service_tier, effective_from_utc_ms) regardless of catalog order", () => {
    const catalog: VersionedRateCardEntry[] = [
      { provider: "OpenAI", model: "gpt-4o", service_tier: "standard", effective_from_utc_ms: T2, rates: { input: 5, cacheRead: 0.5, cacheWrite: 5, output: 15 } },
      { provider: "openai", model: "gpt-4o", service_tier: "batch", effective_from_utc_ms: T0, rates: { input: 0.5, cacheRead: 0.05, cacheWrite: 0.5, output: 2 } },
      { provider: "openai", model: "gpt-4o", service_tier: "standard", effective_from_utc_ms: T0, rates: { input: 1, cacheRead: 0.1, cacheWrite: 1, output: 4 } },
      { provider: "anthropic", model: "gpt-4o", service_tier: "standard", effective_from_utc_ms: T0, rates: { input: 9, cacheRead: 1, cacheWrite: 9, output: 30 } },
    ];

    expect(lookupVersionedRateCard(catalog, "openai", "gpt-4o", T0 - 1, "standard")).toBeNull();
    expect(lookupVersionedRateCard(catalog, "openai", "gpt-4o", T0)?.rates.input).toBe(1);
    expect(lookupVersionedRateCard(catalog, "openai", "gpt-4o", T1, "batch")?.rates.input).toBe(0.5);
    expect(lookupVersionedRateCard(catalog, "openai", "gpt-4o", T2, "standard")?.rates.input).toBe(5);
    expect(lookupVersionedRateCard(catalog, "anthropic", "gpt-4o", T1, "standard")?.rates.input).toBe(9);
  });

  it("preserves provider-reported costs verbatim and only estimates when absent", () => {
    const catalog: VersionedRateCardEntry[] = [
      { provider: "openai", model: "gpt-4o", effective_from_utc_ms: T0, rates: { input: 2, cacheRead: 0.2, cacheWrite: 2, output: 8 } },
    ];
    const segments: UsageSegmentInput[] = [
      // Provider reported $1.75 even though catalog would estimate $2.00 -> preserve $1.75.
      { timestamp_utc_ms: T0, provider: "openai", model: "gpt-4o", tokens: { input: 1_000_000, ...zeroOthers }, provider_reported_cost_usd: 1.75 },
      // Provider reported $0.00 (free tier) with no matching catalog -> still provider_reported, 0 unpriced.
      { timestamp_utc_ms: T0, provider: "ollama", model: "local-llama", tokens: { input: 500_000, ...zeroOthers }, provider_reported_cost_usd: 0 },
      // No provider cost -> estimate from catalog ($2.00).
      { timestamp_utc_ms: T0, provider: "openai", model: "gpt-4o", tokens: { input: 1_000_000, ...zeroOthers }, provider_reported_cost_usd: null },
    ];

    const summary = priceUsageSegments(segments, catalog);
    expect(summary.segments[0]).toMatchObject({ cost_source: "provider_reported", cost_usd: 1.75, applied_rate_effective_from_utc_ms: null, unpriced_tokens: 0 });
    expect(summary.segments[1]).toMatchObject({ cost_source: "provider_reported", cost_usd: 0, unpriced_tokens: 0 });
    expect(summary.segments[2]).toMatchObject({ cost_source: "versioned_rate_card", cost_usd: 2.0, applied_rate_effective_from_utc_ms: T0, unpriced_tokens: 0 });
    expect(summary.provider_reported_cost_usd).toBeCloseTo(1.75, 10);
    expect(summary.estimated_cost_usd).toBeCloseTo(2.0, 10);
    expect(summary.priced_subtotal_usd).toBeCloseTo(3.75, 10);
    expect(summary.unpriced_tokens).toBe(0);
    expect(summary.unpriced_share).toBe(0);
  });

  it("never reports unknown rates as $0.00", () => {
    const unknownSeg: UsageSegmentInput = {
      timestamp_utc_ms: T0,
      provider: "openai",
      model: "mystery-model",
      tokens: { input: 1_000_000, ...zeroOthers },
    };
    const single = priceUsageSegment(unknownSeg, []);
    expect(single.cost_usd).toBeNull();
    expect(single.cost_source).toBe("unpriced");
    expect(single.unpriced_tokens).toBe(1_000_000);

    const summary = priceUsageSegments([unknownSeg], []);
    expect(summary.priced_subtotal_usd).toBeNull();
    expect(summary.unpriced_tokens).toBe(1_000_000);
    expect(summary.unpriced_share).toBe(1);

    const html = renderToStaticMarkup(<TokenEconomicsCard input={make({ usageSegments: [unknownSeg], rateCatalog: [], providers: [], models: [] })} />);
    expect(html).toContain("100.0% unpriced");
    expect(html).toContain("Unknown raw equiv");
    expect(html).not.toContain("$0.00");
  });

  it("parses unpriced_tokens and unpriced_share from live payloads while failing closed on out-of-range values", () => {
    const e = fromLivePayload({
      ...LIVE,
      totals: { ...LIVE.totals, processed_tokens: 3_000_000, unpriced_tokens: 1_000_000, unpriced_share: undefined, unpriced_pct: undefined },
    });
    expect(e.unpricedTokens).toBe(1_000_000);
    expect(e.unpricedShare).toBeCloseTo(1 / 3, 10);
    expect(e.unpricedPct).toBeCloseTo((1 / 3) * 100, 10);

    const bad = fromLivePayload({
      ...LIVE,
      totals: { ...LIVE.totals, processed_tokens: 100, unpriced_tokens: 200, unpriced_share: 1.5, unpriced_pct: undefined },
    });
    expect(bad.unpricedShare).toBeNull();
    expect(bad.unpricedPct).toBeNull();
  });

  it("fails closed on duplicate (provider, model, service_tier, effective_from_utc_ms) keys regardless of catalog order", () => {
    const entryT0: VersionedRateCardEntry = {
      provider: "openai",
      model: "gpt-byok",
      service_tier: "standard",
      effective_from_utc_ms: T0,
      rates: { input: 1, cacheRead: 0.1, cacheWrite: 1, output: 4 },
    };
    const conflictA: VersionedRateCardEntry = {
      provider: "OpenAI",
      model: "gpt-byok",
      service_tier: undefined,
      effective_from_utc_ms: T1,
      rates: { input: 3, cacheRead: 0.3, cacheWrite: 3, output: 12 },
    };
    const conflictB: VersionedRateCardEntry = {
      provider: "openai",
      model: "gpt-byok",
      service_tier: "standard",
      effective_from_utc_ms: T1,
      rates: { input: 9, cacheRead: 0.9, cacheWrite: 9, output: 36 },
    };
    const entryT2: VersionedRateCardEntry = {
      provider: "openai",
      model: "gpt-byok",
      service_tier: "standard",
      effective_from_utc_ms: T2,
      rates: { input: 5, cacheRead: 0.5, cacheWrite: 5, output: 20 },
    };

    const orderAB = [entryT0, conflictA, conflictB, entryT2];
    const orderBA = [entryT2, conflictB, conflictA, entryT0];

    for (const catalog of [orderAB, orderBA]) {
      // Ambiguous T1 slot must fail closed regardless of catalog order.
      expect(lookupVersionedRateCard(catalog, "openai", "gpt-byok", T1, "standard")).toBeNull();
      expect(lookupVersionedRateCard(catalog, "openai", "gpt-byok", T1 + 3_600_000, "standard")).toBeNull();
      // Unique adjacent revisions remain resolvable.
      expect(lookupVersionedRateCard(catalog, "openai", "gpt-byok", T0 + 1_000, "standard")?.rates.input).toBe(1);
      expect(lookupVersionedRateCard(catalog, "openai", "gpt-byok", T2 + 1_000, "standard")?.rates.input).toBe(5);

      const seg = priceUsageSegment(
        {
          timestamp_utc_ms: T1 + 3_600_000,
          provider: "openai",
          model: "gpt-byok",
          service_tier: "standard",
          tokens: { input: 1_000_000, ...zeroOthers },
        },
        catalog,
      );
      expect(seg.cost_usd).toBeNull();
      expect(seg.cost_source).toBe("unpriced");
      expect(seg.applied_rate_effective_from_utc_ms).toBeNull();
      expect(seg.unpriced_tokens).toBe(1_000_000);
    }
  });

  it("treats segments with all null counts or only zero on an unpriced component as unpriced, never $0.00", () => {
    const catalog: VersionedRateCardEntry[] = [
      {
        provider: "openai",
        model: "gpt-byok",
        service_tier: "standard",
        effective_from_utc_ms: T0,
        rates: { input: 3, cacheRead: 0.3, cacheWrite: 3.75, output: null },
      },
    ];

    const allNull = priceUsageSegment(
      {
        timestamp_utc_ms: T0 + 1_000,
        provider: "openai",
        model: "gpt-byok",
        tokens: {},
      },
      catalog,
    );
    expect(allNull.cost_usd).toBeNull();
    expect(allNull.cost_source).toBe("unpriced");
    expect(allNull.applied_rate_effective_from_utc_ms).toBeNull();

    const zeroOnUnpricedOnly = priceUsageSegment(
      {
        timestamp_utc_ms: T0 + 1_000,
        provider: "openai",
        model: "gpt-byok",
        tokens: { input: null, cacheRead: null, cacheWrite: null, output: 0 },
      },
      catalog,
    );
    expect(zeroOnUnpricedOnly.cost_usd).toBeNull();
    expect(zeroOnUnpricedOnly.cost_source).toBe("unpriced");
    expect(zeroOnUnpricedOnly.applied_rate_effective_from_utc_ms).toBeNull();

    // Genuine known zero on a priced component still prices as $0.00.
    const knownZeroPriced = priceUsageSegment(
      {
        timestamp_utc_ms: T0 + 1_000,
        provider: "openai",
        model: "gpt-byok",
        tokens: { input: 0, cacheRead: 0, cacheWrite: 0, output: 0 },
      },
      catalog,
    );
    expect(knownZeroPriced.cost_usd).toBe(0);
    expect(knownZeroPriced.cost_source).toBe("versioned_rate_card");
    expect(knownZeroPriced.applied_rate_effective_from_utc_ms).toBe(T0);

    // Through computeTokenEconomics, all-null segments stay Unknown (not 0 or $0.00).
    const econ = computeTokenEconomics(
      make({
        usageSegments: [{ timestamp_utc_ms: T0 + 1_000, provider: "openai", model: "gpt-byok", tokens: {} }],
        rateCatalog: catalog,
        providers: [],
        models: [],
      }),
    );
    expect(econ.processedTokens).toBeNull();
    expect(econ.totalCostUsd).toBeNull();
  });

  it("preserves known observed token sums when another segment reports null and flags partial/has_missing_counts", () => {
    const catalog: VersionedRateCardEntry[] = [
      {
        provider: "openai",
        model: "gpt-byok",
        service_tier: "standard",
        effective_from_utc_ms: T0,
        rates: { input: 2, cacheRead: 0.2, cacheWrite: 2, output: 8 },
      },
    ];

    const completeSummary = priceUsageSegments(
      [
        { timestamp_utc_ms: T0 + 1_000, provider: "openai", model: "gpt-byok", tokens: { input: 1_000_000, ...zeroOthers } },
      ],
      catalog,
    );
    expect(completeSummary.tokens.input).toBe(1_000_000);
    expect(completeSummary.has_missing_counts).toBe(false);
    expect(completeSummary.partial).toBe(false);
    expect(completeSummary.missing_counts_by_type.input).toBe(false);

    const partialSegments: UsageSegmentInput[] = [
      {
        timestamp_utc_ms: T0 + 1_000,
        provider: "openai",
        model: "gpt-byok",
        tokens: { input: 1_000_000, cacheRead: 500_000, cacheWrite: 0, output: 200_000, reasoning: null },
      },
      {
        timestamp_utc_ms: T0 + 2_000,
        provider: "openai",
        model: "gpt-byok",
        tokens: { input: null, cacheRead: 500_000, cacheWrite: 0, output: 100_000, reasoning: null },
      },
    ];
    const partialSummary = priceUsageSegments(partialSegments, catalog);
    expect(partialSummary.tokens.input).toBe(1_000_000);
    expect(partialSummary.tokens.cacheRead).toBe(1_000_000);
    expect(partialSummary.tokens.output).toBe(300_000);
    expect(partialSummary.tokens.reasoning).toBeNull();
    expect(partialSummary.has_missing_counts).toBe(true);
    expect(partialSummary.partial).toBe(true);
    expect(partialSummary.missing_counts_by_type).toEqual({
      input: true,
      cacheRead: false,
      cacheWrite: false,
      output: false,
      reasoning: true,
    });

    const econ = computeTokenEconomics(
      make({ usageSegments: partialSegments, rateCatalog: catalog, providers: [], models: [] }),
    );
    expect(econ.uncachedInputTokens).toBe(1_000_000);
    expect(econ.cachedInputTokens).toBe(1_000_000);
    expect(econ.outputTokens).toBe(300_000);
    expect(econ.reasoningTokens).toBeNull();
    // Cache hit ratio fails closed because one segment was missing input_tokens.
    expect(econ.cacheHitPct).toBeNull();
  });
});

// ---------------------------------------------------------------------------
// Net prompt-cache savings after cache-write premiums (TTL-aware).
// ---------------------------------------------------------------------------

describe("net prompt-cache savings after cache writes", () => {
  const T0 = Date.UTC(2026, 0, 1);
  const opusCatalog: VersionedRateCardEntry[] = [OPUS_5_5_STANDARD_RATE_CARD];

  it("computes Opus 5.5 100k 1h write net savings: -$0.40 at 0 reads, -$0.02 at 1 read, +$0.36 at 2 reads", () => {
    const seg0: UsageSegmentInput = {
      timestamp_utc_ms: T0 + 1_000,
      provider: "anthropic",
      model: "claude-opus-5-5",
      service_tier: "standard",
      cache_write_ttl: "1h",
      tokens: { input: 0, cacheRead: 0, cacheWrite: 100_000, output: 0, reasoning: 0 },
    };
    const seg1: UsageSegmentInput = {
      ...seg0,
      tokens: { input: 0, cacheRead: 100_000, cacheWrite: 100_000, output: 0, reasoning: 0 },
    };
    const seg2: UsageSegmentInput = {
      ...seg0,
      tokens: { input: 0, cacheRead: 200_000, cacheWrite: 100_000, output: 0, reasoning: 0 },
    };

    const p0 = priceUsageSegment(seg0, opusCatalog);
    const p1 = priceUsageSegment(seg1, opusCatalog);
    const p2 = priceUsageSegment(seg2, opusCatalog);

    expect(p0.net_cache_savings_usd).toBeCloseTo(-0.4, 10);
    expect(p1.net_cache_savings_usd).toBeCloseTo(-0.02, 10);
    expect(p2.net_cache_savings_usd).toBeCloseTo(0.36, 10);

    // Multi-turn sequence (1 write turn + 0 / 1 / 2 read-only follow-up turns) yields identical net savings.
    const readTurn: UsageSegmentInput = {
      timestamp_utc_ms: T0 + 2_000,
      provider: "anthropic",
      model: "claude-opus-5-5",
      service_tier: "standard",
      tokens: { input: 0, cacheRead: 100_000, cacheWrite: 0, output: 0, reasoning: 0 },
    };
    expect(priceUsageSegments([seg0], opusCatalog).net_cache_savings_usd).toBeCloseTo(-0.4, 10);
    expect(priceUsageSegments([seg0, readTurn], opusCatalog).net_cache_savings_usd).toBeCloseTo(-0.02, 10);
    expect(priceUsageSegments([seg0, readTurn, readTurn], opusCatalog).net_cache_savings_usd).toBeCloseTo(0.36, 10);

    // Multiplier-based TTL tariff (1.25x for 5m, 2.0x for 1h) produces identical results.
    const multCatalog: VersionedRateCardEntry[] = [
      {
        provider: "anthropic",
        model: "claude-opus-5-5",
        service_tier: "standard",
        effective_from_utc_ms: T0,
        rates: { input: 4.0, cacheRead: 0.2, cacheWrite: null, output: 20.0 },
        cache_write_multipliers_by_ttl: { "5m": 1.25, "1h": 2.0 },
      },
    ];
    expect(priceUsageSegment(seg0, multCatalog).net_cache_savings_usd).toBeCloseTo(-0.4, 10);
    expect(priceUsageSegment(seg1, multCatalog).net_cache_savings_usd).toBeCloseTo(-0.02, 10);
    expect(priceUsageSegment(seg2, multCatalog).net_cache_savings_usd).toBeCloseTo(0.36, 10);

    // Card renders signed net cache savings clearly (+$0.36 / -$0.40 / -$0.02).
    const html0 = renderToStaticMarkup(
      <TokenEconomicsCard input={make({ usageSegments: [seg0], rateCatalog: opusCatalog, providers: [], models: [] })} />,
    );
    expect(kpi(html0, "net-savings").value).toBe("-$0.40");
    expect(html0).toContain("-$0.40 net");
    expect(html0).toContain("te-pill-neg");

    const html1 = renderToStaticMarkup(
      <TokenEconomicsCard input={make({ usageSegments: [seg1], rateCatalog: opusCatalog, providers: [], models: [] })} />,
    );
    expect(kpi(html1, "net-savings").value).toBe("-$0.02");
    expect(html1).toContain("-$0.02 net");

    const html2 = renderToStaticMarkup(
      <TokenEconomicsCard input={make({ usageSegments: [seg2], rateCatalog: opusCatalog, providers: [], models: [] })} />,
    );
    expect(kpi(html2, "net-savings").value).toBe("+$0.36");
    expect(html2).toContain("+$0.36 net");
  });

  it("reports null (unknown, never 0) when TTL is missing/ambiguous while multiple write rates apply", () => {
    const missingTtlSeg: UsageSegmentInput = {
      timestamp_utc_ms: T0 + 1_000,
      provider: "anthropic",
      model: "claude-opus-5-5",
      service_tier: "standard",
      tokens: { input: 0, cacheRead: 100_000, cacheWrite: 100_000, output: 0, reasoning: 0 },
    };

    const single = priceUsageSegment(missingTtlSeg, opusCatalog);
    expect(single.net_cache_savings_usd).toBeNull();
    expect(single.costs_by_type.cacheWrite).toBeNull();
    expect(single.unpriced_tokens).toBe(100_000);

    const summary = priceUsageSegments([missingTtlSeg], opusCatalog);
    expect(summary.net_cache_savings_usd).toBeNull();

    const econ = computeTokenEconomics(
      make({ usageSegments: [missingTtlSeg], rateCatalog: opusCatalog, providers: [], models: [] }),
    );
    expect(econ.netCacheSavingsUsd).toBeNull();

    const html = renderToStaticMarkup(
      <TokenEconomicsCard input={make({ usageSegments: [missingTtlSeg], rateCatalog: opusCatalog, providers: [], models: [] })} />,
    );
    expect(kpi(html, "net-savings").value).toBe("Unknown");
    expect(html).toContain("Unknown net");
    expect(html).not.toContain("+$0.00");
    expect(html).not.toContain("-$0.00");
  });

  it("reports null (unknown, never 0) when cache-write token count or applicable rate is unknown", () => {
    const unknownWriteCount: UsageSegmentInput = {
      timestamp_utc_ms: T0 + 1_000,
      provider: "anthropic",
      model: "claude-opus-5-5",
      service_tier: "standard",
      cache_write_ttl: "1h",
      tokens: { input: 50_000, cacheRead: 100_000, cacheWrite: null, output: 10_000, reasoning: 0 },
    };
    expect(priceUsageSegment(unknownWriteCount, opusCatalog).net_cache_savings_usd).toBeNull();
    expect(priceUsageSegments([unknownWriteCount], opusCatalog).net_cache_savings_usd).toBeNull();

    const unknownTtlSeg: UsageSegmentInput = {
      ...unknownWriteCount,
      cache_write_ttl: "24h",
      tokens: { input: 0, cacheRead: 100_000, cacheWrite: 100_000, output: 0, reasoning: 0 },
    };
    expect(priceUsageSegment(unknownTtlSeg, opusCatalog).net_cache_savings_usd).toBeNull();

    // Direct helper also fails closed on missing counts or rates.
    expect(
      computeNetCacheSavingsUsd({
        cacheReadTokens: 100_000,
        cacheWriteTokens: null,
        inputRate: 4.0,
        cacheReadRate: 0.2,
        cacheWriteRate: 8.0,
      }),
    ).toBeNull();
    expect(
      computeNetCacheSavingsUsd({
        cacheReadTokens: 100_000,
        cacheWriteTokens: 100_000,
        inputRate: 4.0,
        cacheReadRate: 0.2,
        cacheWriteRate: null,
      }),
    ).toBeNull();

    // Typed TokenEconomicsInput with unknown cacheWrite count fails closed.
    const econ = computeTokenEconomics(make({ tokens: { ...tokens, cacheWrite: null } }));
    expect(econ.netCacheSavingsUsd).toBeNull();
    const html = renderToStaticMarkup(<TokenEconomicsCard input={make({ tokens: { ...tokens, cacheWrite: null } })} />);
    expect(kpi(html, "net-savings").value).toBe("Unknown");
    expect(html).toContain("Unknown net");
  });

  it("preserves provider-reported total cost and exact token totals alongside net cache savings", () => {
    const providerReportedSeg: UsageSegmentInput = {
      timestamp_utc_ms: T0 + 1_000,
      provider: "anthropic",
      model: "claude-opus-5-5",
      service_tier: "standard",
      cache_write_ttl: "1h",
      tokens: { input: 50_000, cacheRead: 200_000, cacheWrite: 100_000, output: 25_000, reasoning: 10_000 },
      provider_reported_cost_usd: 1.54,
    };

    const priced = priceUsageSegment(providerReportedSeg, opusCatalog);
    expect(priced.cost_source).toBe("provider_reported");
    expect(priced.cost_usd).toBe(1.54);
    expect(priced.applied_rate_effective_from_utc_ms).toBeNull();
    expect(priced.observed_tokens).toBe(375_000);
    expect(priced.tokens).toEqual({ input: 50_000, cacheRead: 200_000, cacheWrite: 100_000, output: 25_000, reasoning: 10_000 });
    expect(priced.net_cache_savings_usd).toBeCloseTo(0.36, 10);

    const summary = priceUsageSegments([providerReportedSeg], opusCatalog);
    expect(summary.provider_reported_cost_usd).toBe(1.54);
    expect(summary.priced_subtotal_usd).toBe(1.54);
    expect(summary.total_tokens).toBe(375_000);
    expect(summary.tokens).toEqual({ input: 50_000, cacheRead: 200_000, cacheWrite: 100_000, output: 25_000, reasoning: 10_000 });
    expect(summary.net_cache_savings_usd).toBeCloseTo(0.36, 10);

    const econ = computeTokenEconomics(
      make({ usageSegments: [providerReportedSeg], rateCatalog: opusCatalog, providers: [], models: [] }),
    );
    expect(econ.totalCostUsd).toBe(1.54);
    expect(econ.processedTokens).toBe(375_000);
    expect(econ.uncachedInputTokens).toBe(50_000);
    expect(econ.cachedInputTokens).toBe(200_000);
    expect(econ.cacheWriteTokens).toBe(100_000);
    expect(econ.outputTokens).toBe(25_000);
    expect(econ.reasoningTokens).toBe(10_000);
    expect(econ.netCacheSavingsUsd).toBeCloseTo(0.36, 10);
  });

  it("formats signed USD values and parses signed net_cache_savings_usd from live payloads", () => {
    expect(formatSignedUsd(null)).toBe("Unknown");
    expect(formatSignedUsd(-0.4)).toBe("-$0.40");
    expect(formatSignedUsd(-0.02)).toBe("-$0.02");
    expect(formatSignedUsd(0.36)).toBe("+$0.36");
    expect(formatSignedUsd(-0)).toBe("+$0.00");

    const negLive = fromLivePayload({ ...LIVE, totals: { ...LIVE.totals, net_cache_savings_usd: -0.4 } });
    expect(negLive.netCacheSavingsUsd).toBe(-0.4);
    const negHtml = renderToStaticMarkup(
      <TokenEconomicsCard payload={{ ...LIVE, totals: { ...LIVE.totals, net_cache_savings_usd: -0.4 } }} />,
    );
    expect(kpi(negHtml, "net-savings").value).toBe("-$0.40");
    expect(negHtml).toContain("-$0.40 net");

    // Absent net_cache_savings_usd in live payload stays Unknown, never 0.
    expect(fromLivePayload(LIVE).netCacheSavingsUsd).toBeNull();
  });

  it("fails closed to null (Unknown) when duplicate normalized TTL keys carry conflicting explicit rates in either order", () => {
    const seg = {
      provider: OPUS_5_5_STANDARD_RATE_CARD.provider,
      model: OPUS_5_5_STANDARD_RATE_CARD.model,
      service_tier: OPUS_5_5_STANDARD_RATE_CARD.service_tier,
      timestamp_utc_ms: Date.parse("2026-12-07T07:00:00Z"),
      cache_write_ttl: "1h" as const,
      tokens: { input: 0, cacheRead: 100_000, cacheWrite: 100_000, output: 0, reasoning: 0 },
    };

    for (const conflictingRates of [
      { "1h": 8.0, " 1H ": 5.0 },
      { " 1H ": 5.0, "1h": 8.0 },
    ]) {
      const catalog = [
        {
          ...OPUS_5_5_STANDARD_RATE_CARD,
          cache_write_rates_by_ttl: conflictingRates,
        },
      ];
      const priced = priceUsageSegment(seg, catalog);
      expect(priced.net_cache_savings_usd).toBeNull();
      const econ = computeTokenEconomics(
        make({ usageSegments: [seg], rateCatalog: catalog, providers: [], models: [] }),
      );
      expect(econ.netCacheSavingsUsd).toBeNull();
    }
  });
});

describe("daemon flat totals and by_range summaries", () => {
  const totals = (processed: number, cost: number | null) => ({
    uncached_input_tokens: processed / 10, cached_input_tokens: processed / 2, cache_write_tokens: 0,
    output_tokens: processed / 10, reasoning_tokens: 0, processed_tokens: processed, cache_hit_pct: 80,
    cost_complete: cost !== null, unpriced_tokens: cost === null ? 100 : 0, unpriced_pct: cost === null ? 10 : 0,
    total_cost_usd: cost, cache_savings_usd: cost,
  });
  const scope = (processed: number, cost: number | null) => ({
    totals: totals(processed, cost),
    cost_by_type: null,
    by_provider: [{ provider: "claude", totals: totals(processed, cost) }],
    by_model: [{ provider: "claude", model: "claude-opus-5-5", totals: totals(processed, cost) }],
    daily: [],
  });
  const all = scope(1000, 12.5);
  const payload = {
    schema_version: 1,
    available: true,
    window: { since_day: "2026-11-01", until_day: "2026-12-20", read_at: "2026-12-20T12:00:00Z" },
    ...all.totals,
    by_provider: all.by_provider,
    by_model: all.by_model,
    by_range: { all, "7d": scope(600, null) },
  };

  it("reads the flat headline totals and nested breakdown rows", () => {
    const e = fromLivePayload(payload);
    expect(e.available).toBe(true);
    expect(e.processedTokens).toBe(1000);
    expect(e.totalCostUsd).toBe(12.5);
    expect(e.providers[0]).toMatchObject({ name: "Claude", processedTokens: 1000, sharePct: 100, costUsd: 12.5 });
    expect(e.models[0]).toMatchObject({ name: "claude-opus-5-5", processedTokens: 1000, cacheHitPct: 80 });
  });

  it("scopes by range and provider, leaving unreported ranges and unpriced cost Unknown", () => {
    const e = fromLivePayload(payload);
    const week = selectEconomics(e, "7d", "all");
    expect(week.metrics.processedTokens).toBe(600);
    expect(week.metrics.totalCostUsd).toBeNull();
    expect(selectEconomics(e, "7d", "claude").metrics.processedTokens).toBe(600);
    expect(selectEconomics(e, "24h", "all").missing).toBe(true);
    expect(selectEconomics(e, "24h", "all").metrics.processedTokens).toBeNull();
    expect(selectEconomics(e, "all", "codex").metrics.processedTokens).toBeNull();
  });

  it("keeps a payload with neither totals shape unavailable", () => {
    expect(fromLivePayload({ available: true, by_range: {} }).available).toBe(false);
  });
});
