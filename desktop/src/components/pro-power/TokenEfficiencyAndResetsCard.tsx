import {
  formatPercentHonest,
  formatResetCountdown,
  formatTokensCompact,
  formatTotalTokensSaved,
} from "./proPowerState";
import type { TokenEfficiencyTelemetry } from "./types";

export interface TokenEfficiencyAndResetsCardProps {
  telemetry: TokenEfficiencyTelemetry;
  nowMs: number;
}

export function TokenEfficiencyAndResetsCard({
  telemetry,
  nowMs,
}: TokenEfficiencyAndResetsCardProps) {
  const totalSaved = formatTotalTokensSaved(
    telemetry.estimatedTokensSavedCompaction,
    telemetry.estimatedTokensSavedLeanMcp,
  );
  const compactionSaved = formatTokensCompact(telemetry.estimatedTokensSavedCompaction, true);
  const leanMcpSaved = formatTokensCompact(telemetry.estimatedTokensSavedLeanMcp, true);

  return (
    <article className="card pp-card" data-testid="token-efficiency-card" aria-labelledby="pp-tokens-heading">
      <div className="pp-card-head">
        <div>
          <h2 id="pp-tokens-heading">Token Efficiency &amp; Live Reset Countdowns</h2>
          <p className="muted small">
            Warm-cache hit rate, compaction &amp; lean MCP savings, and per-provider 5h / 7d window resets.
          </p>
        </div>
        <span className="chip">Unverified reports Unknown</span>
      </div>

      <div className="pp-metrics-grid" role="list" aria-label="Token efficiency summary">
        <div className="pp-metric" role="listitem">
          <span className="pp-metric-label">Warm-Cache Hit</span>
          <span className="pp-metric-value" data-testid="token-warm-cache-hit">
            {formatPercentHonest(telemetry.warmCacheHitPct, telemetry.warmCacheHitPct !== null)}
          </span>
          <span className="pp-metric-hint">Prompt prefix reuse</span>
        </div>
        <div className="pp-metric" role="listitem">
          <span className="pp-metric-label">Est. Tokens Saved</span>
          <span className="pp-metric-value" data-testid="token-total-saved">
            {totalSaved}
          </span>
          <span className="pp-metric-hint">
            Compaction {compactionSaved} · Lean MCP {leanMcpSaved}
          </span>
        </div>
      </div>

      <div className="pp-section-block">
        <h3 className="pp-subhead">Per-Provider Burn &amp; Efficiency</h3>
        <div className="pp-provider-grid" data-testid="provider-burn-grid">
          {telemetry.providers.map((p) => (
            <div
              key={p.provider}
              className="pp-provider-tile"
              data-provider-burn={p.provider.toLowerCase()}
            >
              <div className="pp-provider-tile-head">
                <span className="strong">{p.provider}</span>
                <span className={`badge ${p.verified ? "pp-badge-safe" : "pp-badge-neutral"}`}>
                  {p.verified ? "Verified" : "Unknown"}
                </span>
              </div>
              <dl className="pp-mini-facts">
                <dt>Burn</dt>
                <dd data-testid={`burn-${p.provider.toLowerCase()}`}>
                  {formatPercentHonest(p.burnPct, p.verified)}
                </dd>
                <dt>Cache hit</dt>
                <dd data-testid={`cache-${p.provider.toLowerCase()}`}>
                  {formatPercentHonest(p.cacheHitPct, p.verified)}
                </dd>
                <dt>Saved</dt>
                <dd data-testid={`saved-${p.provider.toLowerCase()}`}>
                  {formatTokensCompact(p.tokensSaved, p.verified)}
                </dd>
              </dl>
              {p.note && <p className="muted small pp-tile-note">{p.note}</p>}
            </div>
          ))}
        </div>
      </div>

      <div className="pp-section-block">
        <h3 className="pp-subhead">Live Window Reset Countdowns</h3>
        <div className="pp-reset-grid" data-testid="provider-resets-grid">
          {telemetry.providers.map((p) => {
            const fiveHour = p.verified ? formatResetCountdown(p.fiveHourResetIso, nowMs) : "Unknown";
            const sevenDay = p.verified ? formatResetCountdown(p.sevenDayResetIso, nowMs) : "Unknown";
            return (
              <div
                key={`${p.provider}-resets`}
                className="pp-reset-tile"
                data-provider-reset={p.provider.toLowerCase()}
              >
                <div className="strong">{p.provider}</div>
                <div className="pp-reset-row">
                  <span className="muted small">5h window</span>
                  <span className="mono" data-testid={`reset-5h-${p.provider.toLowerCase()}`}>
                    {fiveHour}
                  </span>
                </div>
                <div className="pp-reset-row">
                  <span className="muted small">7d window</span>
                  <span className="mono" data-testid={`reset-7d-${p.provider.toLowerCase()}`}>
                    {sevenDay}
                  </span>
                </div>
              </div>
            );
          })}
        </div>
      </div>
    </article>
  );
}
