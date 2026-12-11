import { useState } from "react";
import "./token-economics.css";
import {
  COST_TYPES,
  DEFAULT_HISTOGRAM_MODE,
  DEFAULT_HISTOGRAM_RANGE,
  DEFAULT_PROVIDER_FILTER,
  HISTOGRAM_MODES,
  HISTOGRAM_RANGES,
  PROVIDER_FILTERS,
  TOP_MODELS_SHOWN,
  UNKNOWN_LABEL,
  computeTokenEconomics,
  formatCount,
  formatMultiplier,
  formatPct,
  formatSignedUsd,
  formatTokens,
  formatUsd,
  fromLivePayload,
  safeErrorCode,
  safeProvider,
  selectEconomics,
  selectHistogram,
  type BreakdownRow,
  type CostType,
  type HistogramMode,
  type HistogramRange,
  type HistogramView,
  type LiveTokenEconomicsPayload,
  type ProviderFilter,
  type TokenEconomics,
  type TokenEconomicsInput,
} from "./tokenEconomicsModel";

export interface TokenEconomicsCardProps {
  /** Typed model input (rates + counts). */
  input?: TokenEconomicsInput;
  /** Live :8444 `token_economics` object, `{ token_economics }` wrapper, or `/v1/token-economics` JSON. */
  payload?: LiveTokenEconomicsPayload | { token_economics?: LiveTokenEconomicsPayload | null } | null;
  /** When set with `payload`, the payload's window.read_at must be fresh or values are Unknown. */
  nowMs?: number;
  /** Initial selections (the pills change them afterwards). */
  defaultRange?: HistogramRange;
  defaultProvider?: ProviderFilter;
  defaultMode?: HistogramMode;
}

const SEG_CLASS: Record<CostType, string> = {
  input: "te-seg-input",
  cacheRead: "te-seg-cacheRead",
  cacheWrite: "te-seg-cacheWrite",
  output: "te-seg-output",
};

function Kpi({
  id, label, value, sub, ok, neg,
}: { id: string; label: string; value: string; sub: string; ok?: boolean; neg?: boolean }) {
  const tone = value === UNKNOWN_LABEL ? "" : neg ? " is-neg" : ok ? " is-ok" : "";
  return (
    <div className="te-kpi" role="group" aria-labelledby={`te-${id}-l`} data-testid={`te-kpi-${id}`}>
      <div id={`te-${id}-l`} className="te-kpi-label">{label}</div>
      <div
        className={`te-kpi-value${tone}`}
        data-unknown={value.includes(UNKNOWN_LABEL) ? "true" : undefined}
      >
        {value}
      </div>
      <div className="te-kpi-sub">{sub}</div>
    </div>
  );
}

function Rows({ title, rows, showHit }: { title: string; rows: BreakdownRow[]; showHit: boolean }) {
  return (
    <section aria-label={title} className="te-breakdown" data-testid={`te-${title.toLowerCase().replace(/\s+/g, "-")}`}>
      <h3 className="te-list-title">{title}</h3>
      {rows.length === 0 ? (
        <p className="te-muted">{showHit ? "No provider buckets" : "No model buckets"}</p>
      ) : (
        <ul>
          {rows.map((r, idx) => (
            <li key={`${r.provider ?? "u"}-${r.name}-${idx}`} className="te-row">
              <div className="te-row-top">
                <span className={`te-row-name${showHit ? "" : " mono"}`}>{r.name}</span>
                <span className="te-row-meta">
                  {formatTokens(r.processedTokens)} · {formatPct(r.sharePct)} · {formatUsd(r.costUsd)}
                  {showHit && r.cacheHitPct !== null ? ` · ${formatPct(r.cacheHitPct)} hit` : ""}
                </span>
              </div>
              <span className="te-row-bar" aria-hidden="true">
                <span className={safeProvider(r.provider) ? `te-p-${safeProvider(r.provider)}` : undefined} style={{ width: `${r.barPct ?? 0}%` }} />
              </span>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function resolve(props: TokenEconomicsCardProps): TokenEconomics {
  if (props.input) return computeTokenEconomics(props.input);
  return fromLivePayload(props.payload ?? null, props.nowMs);
}

function Pills<K extends string>({ label, options, value, onChange, className }: {
  label: string;
  options: Record<K, string>;
  value: K;
  onChange: (key: K) => void;
  className: string;
}) {
  return (
    <div className={`te-pills ${className}`} role="group" aria-label={label}>
      {(Object.keys(options) as K[]).map((key) => (
        <button key={key} type="button" className="te-pill" aria-pressed={key === value} onClick={() => onChange(key)}>
          {options[key]}
        </button>
      ))}
    </div>
  );
}

export function TokenEconomicsControls({ range, provider, mode, setRange, setProvider, setMode }: {
  range: HistogramRange;
  provider: ProviderFilter;
  mode: HistogramMode;
  setRange: (r: HistogramRange) => void;
  setProvider: (p: ProviderFilter) => void;
  setMode: (m: HistogramMode) => void;
}) {
  return (
    <div className="te-controls" data-testid="te-controls">
      <Pills label="Time range" options={HISTOGRAM_RANGES} value={range} onChange={setRange} className="te-hist-ranges" />
      <Pills label="Provider filter" options={PROVIDER_FILTERS} value={provider} onChange={setProvider} className="te-providers" />
      <div className="te-mode">
        <span className="te-mode-label" aria-hidden="true">Volume:</span>
        <Pills label="Histogram volume" options={HISTOGRAM_MODES} value={mode} onChange={setMode} className="te-modes" />
      </div>
    </div>
  );
}

function Histogram({ data, range, provider, mode }: {
  data: HistogramView | null;
  range: HistogramRange;
  provider: ProviderFilter;
  mode: HistogramMode;
}) {
  const title = mode === "provider" ? "Token Volume by Provider" : "Token & Cache Economics Histogram";
  const scope = provider === "all" ? HISTOGRAM_RANGES[range] : `${HISTOGRAM_RANGES[range]} · ${PROVIDER_FILTERS[provider]}`;
  const missing = mode === "provider" || provider !== "all" ? `No per-provider bucket data for ${scope}` : `No bucket data for ${scope}`;
  return (
    <section aria-label={title} className="te-cost-box" data-testid="te-histogram" data-mode={mode}>
      <div className="te-cost-head te-hist-head">
        <h3>{title}</h3>
      </div>
      {data === null ? (
        <p className="te-muted" role="status">{missing}</p>
      ) : (
        <>
          <p className="te-hist-summary" role="status">
            Peak {formatTokens(data.peak)} · Total {formatTokens(data.total)} tokens
          </p>
          <div className="te-hist-chart" role="group" aria-label={`${scope} token buckets`}>
            {data.buckets.map(({ startAt, stacks }) => {
              const label = `${startAt}: ${stacks.map((s) => `${s.label} ${formatCount(s.tokens)} tokens`).join("; ")}`;
              return (
                <div key={startAt} className="te-hist-bar" role="img" aria-label={label} title={label} tabIndex={0}>
                  {stacks.map((s) => (
                    <span key={s.key} className={s.className} style={{ height: `${data.peak === 0 ? 0 : (s.tokens / data.peak) * 100}%` }} />
                  ))}
                </div>
              );
            })}
          </div>
          <div className="te-hist-axis" aria-hidden="true">
            <span>{data.buckets[0].startAt.slice(0, 16).replace("T", " ")} UTC</span>
            {data.buckets.length > 1 && (
              <span>{data.buckets[data.buckets.length - 1].startAt.slice(0, 16).replace("T", " ")} UTC</span>
            )}
          </div>
          <ul className="te-legend">
            {data.series.map((s) => (
              <li key={s.key}><span className={`te-swatch ${s.className}`} aria-hidden="true" />{s.label}</li>
            ))}
          </ul>
        </>
      )}
    </section>
  );
}

export function TokenEconomicsCard(props: TokenEconomicsCardProps) {
  const e = resolve(props);
  const [range, setRange] = useState<HistogramRange>(props.defaultRange ?? DEFAULT_HISTOGRAM_RANGE);
  const [provider, setProvider] = useState<ProviderFilter>(props.defaultProvider ?? DEFAULT_PROVIDER_FILTER);
  const [mode, setMode] = useState<HistogramMode>(props.defaultMode ?? DEFAULT_HISTOGRAM_MODE);
  const controls = (
    <TokenEconomicsControls range={range} provider={provider} mode={mode} setRange={setRange} setProvider={setProvider} setMode={setMode} />
  );
  const histogram = <Histogram data={selectHistogram(e, range, provider, mode)} range={range} provider={provider} mode={mode} />;

  if (!e.available || (e.freshness !== "fresh" && e.error)) {
    return (
      <details className="te-card" open data-testid="token-economics-card" data-freshness={e.freshness}>
        <summary className="te-summary">
          <h2 id="te-heading">Token &amp; Cache Economics</h2>
          <span className="te-pill" data-testid="te-hit-pill">Unavailable</span>
        </summary>
        <div className="te-body">
          <p role={e.error === "no_data" ? "status" : "alert"} className="te-banner" data-testid="te-banner">
            Token economics unavailable ({safeErrorCode(e.error)}). Values are Unknown, not zero.
          </p>
          {controls}
          {histogram}
        </div>
      </details>
    );
  }

  const sel = selectEconomics(e, range, provider);
  const m = sel.metrics;
  const top = sel.topModel;
  const banner =
    e.freshness === "fresh"
      ? null
      : e.freshness === "stale"
        ? "Telemetry is stale. Values are Unknown, not zero."
        : "No telemetry received. Values are Unknown, not zero.";
  const hitTxt = m.cacheHitPct === null ? UNKNOWN_LABEL : `${m.cacheHitPct.toFixed(1)}% hit`;
  const savTxt = m.cacheSavingsUsd === null ? UNKNOWN_LABEL : `${formatUsd(m.cacheSavingsUsd)} saved`;
  const netSavTxt = m.netCacheSavingsUsd === null ? `${UNKNOWN_LABEL} net` : `${formatSignedUsd(m.netCacheSavingsUsd)} net`;
  const unpricedTxt = m.unpricedPct === null ? `${UNKNOWN_LABEL} unpriced` : `${m.unpricedPct.toFixed(1)}% unpriced`;
  const sub = `${sel.windowLabel} · ${formatTokens(m.processedTokens)} processed · ${formatUsd(m.totalCostUsd)} raw equiv · ${unpricedTxt}`;
  const costAria =
    m.totalCostUsd === null
      ? "Cost by type: Unknown"
      : `Cost by type: ${m.segments.map((s) => `${s.label} ${formatPct(s.pct)}`).join(", ")}`;

  return (
    <details className="te-card" open aria-labelledby="te-heading" data-testid="token-economics-card" data-freshness={e.freshness}>
      <summary className="te-summary">
        <div className="te-summary-left">
          <div className="te-summary-title">
            <h2 id="te-heading">Token &amp; Cache Economics</h2>
            <span className="te-pill" data-testid="te-hit-pill">{hitTxt}</span>
            <span className="te-pill te-pill-accent" data-testid="te-savings-pill">{savTxt}</span>
            <span
              className={`te-pill${m.netCacheSavingsUsd !== null && m.netCacheSavingsUsd < 0 ? " te-pill-neg" : " te-pill-accent"}`}
              data-testid="te-net-savings-pill"
              data-unknown={m.netCacheSavingsUsd === null ? "true" : undefined}
            >
              {netSavTxt}
            </span>
          </div>
          <div className="te-summary-sub" data-testid="te-sub">{sub}</div>
        </div>
        <span className="te-chevron" aria-hidden="true">▾</span>
      </summary>

      <div className="te-body">
        {banner && <p role="alert" className="te-banner" data-testid="te-banner">{banner}</p>}
        {controls}
        {sel.missing && (
          <p role="status" className="te-banner te-scope" data-testid="te-scope">
            No {sel.windowLabel} rollup reported. Values are Unknown, not zero.
          </p>
        )}
        {!sel.rangeScoped && (
          <p className="te-muted te-scope" data-testid="te-scope">
            Range totals not reported; metrics show {sel.windowLabel}.
          </p>
        )}
        <div className="te-kpis">
          <Kpi id="processed" label="Processed Tokens" value={formatTokens(m.processedTokens)} sub={`${formatCount(m.records)} turns`} />
          <Kpi
            id="savings"
            label="Cache Savings"
            ok
            value={formatUsd(m.cacheSavingsUsd)}
            sub={m.cacheMultiplier === null ? "—" : `${formatMultiplier(m.cacheMultiplier)} raw cost`}
          />
          <Kpi
            id="net-savings"
            label="Net Cache Savings"
            ok={m.netCacheSavingsUsd !== null && m.netCacheSavingsUsd >= 0}
            neg={m.netCacheSavingsUsd !== null && m.netCacheSavingsUsd < 0}
            value={formatSignedUsd(m.netCacheSavingsUsd)}
            sub={
              m.netCacheSavingsUsd === null
                ? "Write cost or TTL unknown"
                : m.netCacheSavingsUsd < 0
                  ? "After cache-write premium"
                  : "Net after cache writes"
            }
          />
          <Kpi
            id="cached"
            label="Cached Input"
            value={formatTokens(m.cachedInputTokens)}
            sub={m.cacheHitPct === null ? UNKNOWN_LABEL : `${formatPct(m.cacheHitPct)} of observed input`}
          />
          <Kpi
            id="uncached"
            label="Uncached & Output"
            value={`${formatTokens(m.uncachedInputTokens)} / ${formatTokens(m.outputTokens)}`}
            sub={`${formatTokens(m.cacheWriteTokens)} write · ${formatTokens(m.reasoningTokens)} reasoning`}
          />
          <Kpi
            id="top-model"
            label="Top Model"
            value={top === null ? UNKNOWN_LABEL : top.name}
            sub={top === null ? UNKNOWN_LABEL : `${formatTokens(top.processedTokens)} · ${formatPct(top.sharePct)}`}
          />
        </div>

        {histogram}

        <section aria-label="API-equivalent cost by type" className="te-cost-box">
          <div className="te-cost-head">
            <h3>API-Equiv Cost Breakdown</h3>
            <span>{formatUsd(m.totalCostUsd)}</span>
          </div>
          <div className="te-costbar" role="img" aria-label={costAria} data-testid="te-costbar">
            {m.totalCostUsd !== null &&
              m.segments.map((s) =>
                s.pct !== null ? (
                  <span
                    key={s.type}
                    className={`te-seg ${SEG_CLASS[s.type]}`}
                    style={{ width: `${s.pct}%` }}
                    title={`${s.label} ${formatUsd(s.costUsd)}`}
                  />
                ) : null,
              )}
          </div>
          <ul className="te-legend">
            {COST_TYPES.map((k) => {
              const s = m.segments.find((x) => x.type === k)!;
              return (
                <li key={k}>
                  <span className={`te-swatch ${SEG_CLASS[k]}`} aria-hidden="true" />
                  {s.label} {formatUsd(s.costUsd)}
                </li>
              );
            })}
          </ul>
        </section>

        <div className="te-breakdowns">
          <Rows title="By Provider" rows={m.providers} showHit />
          <Rows title="Top Models" rows={m.models.slice(0, TOP_MODELS_SHOWN)} showHit={false} />
        </div>
      </div>
    </details>
  );
}
