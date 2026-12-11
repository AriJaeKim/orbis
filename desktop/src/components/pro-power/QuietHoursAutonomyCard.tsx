import { useState } from "react";
import { BREAKER_BOUNDS, clampInt, DEFAULT_AUTONOMY_TICKS, sanitizeTime } from "./proPowerState";
import type { CircuitBreakerConfig, QuietHoursConfig } from "./types";

export interface QuietHoursAutonomyCardProps {
  quietHours: QuietHoursConfig;
  circuitBreaker: CircuitBreakerConfig;
  autonomyTicks: Record<string, boolean>;
  onUpdateQuietHours: (patch: Partial<QuietHoursConfig>) => void;
  onUpdateCircuitBreaker: (patch: Partial<CircuitBreakerConfig>) => void;
  onToggleAutonomyTick: (tickId: string, enabled: boolean) => void;
}

function DraftPreferenceInput({
  id,
  value,
  onCommit,
  numeric = false,
}: {
  id: string;
  value: string | number;
  onCommit: (draft: string) => void;
  numeric?: boolean;
}) {
  const [draft, setDraft] = useState<string | null>(null);
  return (
    <input
      id={id}
      type="text"
      inputMode={numeric ? "numeric" : undefined}
      placeholder={numeric ? undefined : "HH:MM"}
      value={draft ?? String(value)}
      onChange={(e) => setDraft(e.target.value)}
      onBlur={(e) => {
        if (draft !== null) onCommit(e.currentTarget.value.trim());
        setDraft(null);
      }}
      onKeyDown={(e) => {
        if (e.key === "Enter") e.currentTarget.blur();
      }}
    />
  );
}

function commitInteger(draft: string, min: number, max: number, current: number): number {
  return clampInt(/^\d+$/.test(draft) ? Number(draft) : undefined, min, max, current);
}

export function QuietHoursAutonomyCard({
  quietHours,
  circuitBreaker,
  autonomyTicks,
  onUpdateQuietHours,
  onUpdateCircuitBreaker,
  onToggleAutonomyTick,
}: QuietHoursAutonomyCardProps) {
  return (
    <article className="card pp-card" data-testid="quiet-hours-card" aria-labelledby="pp-quiet-heading">
      <div className="pp-card-head">
        <div>
          <h2 id="pp-quiet-heading">Quiet Hours &amp; Overnight Autonomy Breaker</h2>
          <p className="muted small">
            Local draft preferences. Scheduler enforcement is pending.
          </p>
        </div>
        <span
          className={`badge ${quietHours.enabled ? "pp-badge-info" : "pp-badge-neutral"}`}
          data-testid="quiet-hours-badge"
        >
          {quietHours.enabled
            ? `Draft Quiet Hours ${quietHours.startTime}–${quietHours.endTime}`
            : "Quiet Hours Draft Off"}
        </span>
      </div>

      <div className="pp-section-block">
        <div className="pp-toggle-row">
          <label className="pp-switch-label" htmlFor="pp-quiet-enabled">
            <input
              id="pp-quiet-enabled"
              type="checkbox"
              checked={quietHours.enabled}
              onChange={(e) => onUpdateQuietHours({ enabled: e.target.checked })}
            />
            <span className="strong">Enable Quiet Hours draft</span>
          </label>

          <label className="pp-switch-label" htmlFor="pp-silent-log-only">
            <input
              id="pp-silent-log-only"
              type="checkbox"
              checked={quietHours.silentLogOnly}
              onChange={(e) => onUpdateQuietHours({ silentLogOnly: e.target.checked })}
            />
            <span>Silent log-only mode (activity log and Daily Brief only)</span>
          </label>
        </div>

        <div className="pp-inputs-grid">
          <div className="field">
            <label htmlFor="pp-quiet-start">Quiet Start</label>
            <DraftPreferenceInput
              id="pp-quiet-start"
              value={quietHours.startTime}
              onCommit={(draft) => onUpdateQuietHours({ startTime: sanitizeTime(draft, quietHours.startTime) })}
            />
          </div>
          <div className="field">
            <label htmlFor="pp-quiet-end">Quiet End</label>
            <DraftPreferenceInput
              id="pp-quiet-end"
              value={quietHours.endTime}
              onCommit={(draft) => onUpdateQuietHours({ endTime: sanitizeTime(draft, quietHours.endTime) })}
            />
          </div>
        </div>
      </div>

      <div className="pp-section-block">
        <h3 className="pp-subhead">Overnight Circuit Breaker</h3>
        <div className="pp-inputs-grid">
          <div className="field">
            <label htmlFor="pp-max-failures">
              Max consecutive failures ({BREAKER_BOUNDS.minFailures}–{BREAKER_BOUNDS.maxFailures})
            </label>
            <DraftPreferenceInput
              id="pp-max-failures"
              numeric
              value={circuitBreaker.maxConsecutiveFailures}
              onCommit={(draft) => onUpdateCircuitBreaker({
                maxConsecutiveFailures: commitInteger(draft, BREAKER_BOUNDS.minFailures,
                  BREAKER_BOUNDS.maxFailures, circuitBreaker.maxConsecutiveFailures),
              })}
            />
          </div>

          <div className="field">
            <label htmlFor="pp-ram-ceiling">
              RAM abort ceiling ({BREAKER_BOUNDS.minRamPct}–{BREAKER_BOUNDS.maxRamPct}%)
            </label>
            <DraftPreferenceInput
              id="pp-ram-ceiling"
              numeric
              value={circuitBreaker.ramAbortCeilingPct}
              onCommit={(draft) => onUpdateCircuitBreaker({
                ramAbortCeilingPct: commitInteger(draft, BREAKER_BOUNDS.minRamPct,
                  BREAKER_BOUNDS.maxRamPct, circuitBreaker.ramAbortCeilingPct),
              })}
            />
          </div>

          <div className="field">
            <label htmlFor="pp-cap-floor">
              Provider weekly cap floor ({BREAKER_BOUNDS.minWeeklyCapFloorPct}–
              {BREAKER_BOUNDS.maxWeeklyCapFloorPct}%)
            </label>
            <DraftPreferenceInput
              id="pp-cap-floor"
              numeric
              value={circuitBreaker.providerWeeklyCapFloorPct}
              onCommit={(draft) => onUpdateCircuitBreaker({
                providerWeeklyCapFloorPct: commitInteger(draft, BREAKER_BOUNDS.minWeeklyCapFloorPct,
                  BREAKER_BOUNDS.maxWeeklyCapFloorPct, circuitBreaker.providerWeeklyCapFloorPct),
              })}
            />
          </div>
        </div>
      </div>

      <div className="pp-section-block">
        <h3 className="pp-subhead">Recurring Autonomy Ticks</h3>
        <ul className="pp-tick-list" data-testid="autonomy-ticks-list">
          {DEFAULT_AUTONOMY_TICKS.map((tick) => {
            const isEnabled = autonomyTicks[tick.id] ?? tick.enabled;
            return (
              <li key={tick.id} className="pp-tick-row" data-tick-id={tick.id}>
                <div className="pp-item-main">
                  <div className="pp-tick-title-line">
                    <span className="strong">{tick.label}</span>
                    <span className="chip">{tick.cadence}</span>
                  </div>
                  <span className="muted small">{tick.description}</span>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={isEnabled}
                  aria-label={`${tick.label}: ${isEnabled ? "Enabled" : "Paused"}`}
                  className={`btn pp-tick-toggle ${isEnabled ? "active" : ""}`}
                  onClick={() => onToggleAutonomyTick(tick.id, !isEnabled)}
                >
                  {isEnabled ? "Enabled" : "Paused"}
                </button>
              </li>
            );
          })}
        </ul>
      </div>
    </article>
  );
}
