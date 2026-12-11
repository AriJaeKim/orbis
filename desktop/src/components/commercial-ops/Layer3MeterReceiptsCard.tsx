import { useState } from "react";
import {
  formatOptionalMs,
  formatOptionalPct,
  formatOptionalTokens,
  formatOptionalUsd,
} from "./storage";
import {
  DEFAULT_HARNESS_ADAPTERS,
  DEFAULT_ROUTING_RECEIPTS,
  DEFAULT_TURN_METER,
  type HarnessAdapterCapability,
  type RoutingOutcome,
  type RoutingReceipt,
  type TurnMeterDisplayMode,
  type TurnMeterSnapshot,
} from "./types";

export interface Layer3MeterReceiptsCardProps {
  demoMode?: boolean;
  turnMeter?: TurnMeterSnapshot;
  adapters?: HarnessAdapterCapability[];
  receipts?: RoutingReceipt[];
  initialDisplayMode?: TurnMeterDisplayMode;
  initialOutcomeFilter?: RoutingOutcome | "all";
}

const OUTCOME_FILTERS: Array<{ value: RoutingOutcome | "all"; label: string }> = [
  { value: "all", label: "All" },
  { value: "SelectorAccepted", label: "SelectorAccepted" },
  { value: "Fallback", label: "Fallback" },
  { value: "NoEligibleRoute", label: "NoEligibleRoute" },
];

export function formatCompactTurnLine(meter: TurnMeterSnapshot): string {
  const tokens = formatOptionalTokens(meter.totalTokens);
  const cache = formatOptionalPct(meter.cacheHitPct);
  const ram = formatOptionalPct(meter.ramPct);
  const latency = formatOptionalMs(meter.latencyMs);
  const cost = formatOptionalUsd(meter.costUsd);
  return `[${meter.harness} · ${meter.model}] tok:${tokens} · cache:${cache} · ram:${ram} · lat:${latency} · cost:${cost}`;
}

export function filterRoutingReceipts(
  receipts: RoutingReceipt[],
  outcomeFilter: RoutingOutcome | "all",
): RoutingReceipt[] {
  if (outcomeFilter === "all") return receipts;
  return receipts.filter((r) => r.outcome === outcomeFilter);
}

function outcomeClass(outcome: RoutingOutcome): string {
  switch (outcome) {
    case "SelectorAccepted":
      return "co-outcome-accepted";
    case "Fallback":
      return "co-outcome-fallback";
    case "NoEligibleRoute":
      return "co-outcome-rejected";
  }
}

function adapterStatusClass(status: HarnessAdapterCapability["status"]): string {
  switch (status) {
    case "active":
      return "co-status-ok";
    case "standby":
      return "co-status-warn";
    case "unavailable":
      return "co-status-bad";
  }
}

export function Layer3MeterReceiptsCard({
  demoMode = false,
  turnMeter = demoMode ? DEFAULT_TURN_METER : undefined,
  adapters = demoMode ? DEFAULT_HARNESS_ADAPTERS : undefined,
  receipts = demoMode ? DEFAULT_ROUTING_RECEIPTS : undefined,
  initialDisplayMode = "compact_line",
  initialOutcomeFilter = "all",
}: Layer3MeterReceiptsCardProps) {
  const [displayMode, setDisplayMode] = useState<TurnMeterDisplayMode>(initialDisplayMode);
  const [outcomeFilter, setOutcomeFilter] = useState<RoutingOutcome | "all">(initialOutcomeFilter);

  const visibleReceipts = filterRoutingReceipts(receipts ?? [], outcomeFilter);

  return (
    <section
      className="co-card"
      aria-labelledby="co-layer3-heading"
      data-testid="layer3-meter-receipts-card"
    >
      <div className="co-card-head">
        <div className="co-card-title-group">
          <h2 id="co-layer3-heading">Layer-3 Turn Meter &amp; Routing Receipts</h2>
          {demoMode && <span className="co-chip">Demo telemetry</span>}
          <p className="co-muted co-small">
            Harness-agnostic per-turn telemetry, adapter capability matrix, and host-revalidated routing audit.
          </p>
        </div>
        <div
          className="co-seg"
          role="radiogroup"
          aria-label="Turn meter display mode"
        >
          <button
            type="button"
            role="radio"
            aria-checked={displayMode === "compact_line"}
            className={`co-seg-btn${displayMode === "compact_line" ? " active" : ""}`}
            onClick={() => setDisplayMode("compact_line")}
          >
            compact_line
          </button>
          <button
            type="button"
            role="radio"
            aria-checked={displayMode === "minimal_hud"}
            className={`co-seg-btn${displayMode === "minimal_hud" ? " active" : ""}`}
            onClick={() => setDisplayMode("minimal_hud")}
          >
            minimal_hud
          </button>
        </div>
      </div>

      {/* Turn Meter */}
      <div className="co-subsection" aria-label="Turn Meter">
        <div className="co-subhead">
          <h3>Turn Meter</h3>
          {turnMeter && (
            <span className="co-chip co-mono">{turnMeter.turnId} · {turnMeter.timestamp}</span>
          )}
        </div>

        {turnMeter ? (displayMode === "compact_line" ? (
          <div className="co-compact-line co-mono" data-mode="compact_line">
            {formatCompactTurnLine(turnMeter)}
          </div>
        ) : (
          <div className="co-minimal-hud" data-mode="minimal_hud">
            <span className="co-hud-pill co-mono">{turnMeter.harness}</span>
            <span className="co-hud-pill co-mono">
              Tok {formatOptionalTokens(turnMeter.totalTokens)}
            </span>
            <span className="co-hud-pill co-mono">
              Cache {formatOptionalPct(turnMeter.cacheHitPct)}
            </span>
            <span className="co-hud-pill co-mono">
              RAM {formatOptionalPct(turnMeter.ramPct)}
            </span>
            <span className="co-hud-pill co-mono">
              {formatOptionalMs(turnMeter.latencyMs)}
            </span>
            <span className="co-hud-pill co-mono">
              {formatOptionalUsd(turnMeter.costUsd)}
            </span>
          </div>
        )) : (
          <p className="co-muted" role="status">Live turn telemetry unavailable.</p>
        )}

        {turnMeter && <dl className="co-metric-grid">
          <div className="co-metric-tile">
            <dt>Per-Turn Tokens</dt>
            <dd className="co-mono">{formatOptionalTokens(turnMeter.totalTokens)}</dd>
            <span className="co-muted co-small co-mono">
              in {formatOptionalTokens(turnMeter.inputTokens)} / out{" "}
              {formatOptionalTokens(turnMeter.outputTokens)}
            </span>
          </div>
          <div className="co-metric-tile">
            <dt>Cache Hit %</dt>
            <dd className="co-mono">{formatOptionalPct(turnMeter.cacheHitPct)}</dd>
          </div>
          <div className="co-metric-tile">
            <dt>RAM %</dt>
            <dd className="co-mono">{formatOptionalPct(turnMeter.ramPct)}</dd>
          </div>
          <div className="co-metric-tile">
            <dt>Latency</dt>
            <dd className="co-mono">{formatOptionalMs(turnMeter.latencyMs)}</dd>
          </div>
          <div className="co-metric-tile">
            <dt>Turn Cost</dt>
            <dd className="co-mono">{formatOptionalUsd(turnMeter.costUsd)}</dd>
          </div>
        </dl>}
      </div>

      {/* Harness Adapters Capability Matrix */}
      <div className="co-subsection" aria-label="Harness Adapters capability matrix">
        <div className="co-subhead">
          <h3>Harness Adapters</h3>
          <span className="co-chip">
            {adapters ? `${adapters.filter((a) => a.status === "active").length} of ${adapters.length} active` : "Unavailable"}
          </span>
        </div>
        <div className="co-table-wrap">
          <table className="co-table">
            <thead>
              <tr>
                <th scope="col">Adapter</th>
                <th scope="col">Status</th>
                <th scope="col">Turn Meter</th>
                <th scope="col">Receipts</th>
                <th scope="col">Cache</th>
                <th scope="col">BYOK</th>
                <th scope="col">Protocol</th>
              </tr>
            </thead>
            <tbody>
              {adapters?.map((adapter) => (
                <tr key={adapter.id}>
                  <td className="co-strong">{adapter.name}</td>
                  <td>
                    <span className={`co-badge ${adapterStatusClass(adapter.status)}`}>
                      {adapter.status}
                    </span>
                  </td>
                  <td>{adapter.turnMeter ? "Yes" : "No"}</td>
                  <td>{adapter.routingReceipts ? "Yes" : "No"}</td>
                  <td>{adapter.cacheTelemetry ? "Yes" : "No"}</td>
                  <td>{adapter.byokSupported ? "Yes" : "Local"}</td>
                  <td className="co-mono co-small co-muted">{adapter.protocol}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>

      {/* Host-Filtered Routing Receipts */}
      <div className="co-subsection" aria-label="Host-Filtered Routing Receipts">
        <div className="co-subhead">
          <div>
            <h3>Host-Filtered Routing Receipts</h3>
            <p className="co-muted co-small">
              Every candidate is revalidated by the host policy engine; sensitive routing internals are redacted.
            </p>
          </div>
          <div className="co-filter-bar" role="group" aria-label="Filter routing receipts by outcome">
            {OUTCOME_FILTERS.map((f) => (
              <button
                key={f.value}
                type="button"
                aria-pressed={outcomeFilter === f.value}
                className={`co-filter-btn${outcomeFilter === f.value ? " active" : ""}`}
                onClick={() => setOutcomeFilter(f.value)}
              >
                {f.label}
              </button>
            ))}
          </div>
        </div>

        <div className="co-table-wrap">
          <table className="co-table">
            <thead>
              <tr>
                <th scope="col">Timestamp</th>
                <th scope="col">Candidate Offered</th>
                <th scope="col">Host-Revalidated Outcome</th>
                <th scope="col">Redacted Reason</th>
              </tr>
            </thead>
            <tbody>
              {visibleReceipts.length === 0 ? (
                <tr>
                  <td colSpan={4} className="co-muted">
                    {receipts ? "No routing receipts match the selected filter." : "Live routing receipts unavailable."}
                  </td>
                </tr>
              ) : (
                visibleReceipts.map((receipt) => (
                  <tr key={receipt.id}>
                    <td className="co-mono co-small">{receipt.timestamp}</td>
                    <td className="co-strong">{receipt.candidateOffered}</td>
                    <td>
                      <span className={`co-badge ${outcomeClass(receipt.outcome)}`}>
                        {receipt.outcome}
                      </span>
                    </td>
                    <td className="co-mono co-small co-wrap">{receipt.redactedReason}</td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>
      </div>
    </section>
  );
}
