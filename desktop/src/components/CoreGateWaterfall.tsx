import "./coreGateWaterfall.css";

export type GateRunStatus = "pass" | "fail" | "running" | "queued" | "cancelled" | "unknown";

export interface CoreGateRun {
  id: string;
  label: string;
  sha?: string | null;
  status: GateRunStatus | string;
  durationMs?: number | null;
  testsRan?: number | null;
  testsFailed?: number | null;
  failingShard?: string | null;
  startedAt?: string | null;
}

export interface CoreGateWaterfallProps {
  runs: readonly CoreGateRun[] | null | undefined;
  maxDurationMs?: number | null;
  selectedRunId?: string | null;
  onSelectRun?: (run: CoreGateRun) => void;
  label?: string;
  emptyReason?: string;
  className?: string;
}

type NormalizedStatus = "pass" | "fail" | "running" | "queued" | "cancelled" | "unknown";

function normalizeStatus(raw: string | null | undefined): NormalizedStatus {
  const s = (raw ?? "").trim().toLowerCase();
  if (s === "pass" || s === "passed" || s === "ok") return "pass";
  if (s === "fail" || s === "failed" || s === "error") return "fail";
  if (s === "running" || s === "active" || s === "in_progress") return "running";
  if (s === "queued" || s === "pending") return "queued";
  if (s === "cancelled" || s === "canceled") return "cancelled";
  return "unknown";
}

function statusPillLabel(status: NormalizedStatus): string {
  switch (status) {
    case "pass":
      return "PASS";
    case "fail":
      return "FAIL";
    case "running":
      return "RUNNING";
    case "queued":
      return "QUEUED";
    case "cancelled":
      return "CANCELLED";
    default:
      return "—";
  }
}

function statusToneClass(status: NormalizedStatus): string {
  if (status === "pass") return "is-pass";
  if (status === "fail") return "is-fail";
  if (status === "running") return "is-running";
  return "is-muted";
}

function formatDurationMs(ms: number | null | undefined): string | null {
  if (typeof ms !== "number" || !Number.isFinite(ms) || ms < 0) return null;
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const totalSec = ms / 1000;
  if (totalSec < 60) return `${totalSec.toFixed(1)}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = Math.round(totalSec % 60);
  return `${mins}m ${String(secs).padStart(2, "0")}s`;
}

function isValidNonNegative(value: number | null | undefined): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0;
}

/**
 * Compact Tufte-grade horizontal duration waterfall for CORE gate_queue runs.
 * Uses a strict 0-baseline for duration bars and renders an honest `—` when telemetry is absent.
 */
export function CoreGateWaterfall({
  runs,
  maxDurationMs,
  selectedRunId = null,
  onSelectRun,
  label = "CORE Gate Waterfall",
  emptyReason = "No gate_queue runs recorded",
  className,
}: CoreGateWaterfallProps) {
  if (!runs || runs.length === 0) {
    return (
      <div
        className={`fw-waterfall fw-waterfall-empty${className ? ` ${className}` : ""}`}
        role="region"
        aria-label={label}
      >
        <span
          className="fw-waterfall-unknown"
          title={emptyReason}
          aria-label={`${label}: unavailable`}
        >
          —
        </span>
      </div>
    );
  }

  const validDurations = runs
    .map((r) => r.durationMs)
    .filter(isValidNonNegative);

  // Strict 0-baseline: bar scale always starts at 0ms.
  const effectiveMaxMs = isValidNonNegative(maxDurationMs) && maxDurationMs > 0
    ? maxDurationMs
    : Math.max(...validDurations, 0);

  return (
    <div
      className={`fw-waterfall${className ? ` ${className}` : ""}`}
      role="region"
      aria-label={label}
      data-baseline="0"
    >
      <div className="fw-waterfall-header">
        <span>{label}</span>
        <span className="fw-tabular">{runs.length} runs</span>
      </div>
      <div className="fw-waterfall-list" role="list">
        {runs.map((run) => {
          const status = normalizeStatus(run.status);
          const tone = statusToneClass(status);
          const durationText = formatDurationMs(run.durationMs);
          const hasDuration = isValidNonNegative(run.durationMs);
          const widthPct = hasDuration && effectiveMaxMs > 0
            ? Math.min(100, Math.max(0, (run.durationMs! / effectiveMaxMs) * 100))
            : null;
          const hasRan = isValidNonNegative(run.testsRan);
          const hasFailed = isValidNonNegative(run.testsFailed);
          const isSelected = selectedRunId !== null && selectedRunId === run.id;

          return (
            <button
              key={run.id}
              type="button"
              role="listitem"
              className={`fw-waterfall-row${isSelected ? " is-selected" : ""}`}
              aria-pressed={selectedRunId !== null ? isSelected : undefined}
              onClick={() => onSelectRun?.(run)}
              title={run.failingShard ? `Failing shard: ${run.failingShard}` : run.label}
            >
              <span className={`fw-waterfall-status ${tone}`}>
                <span className="fw-waterfall-dot" aria-hidden="true" />
                <span>{statusPillLabel(status)}</span>
              </span>

              <span className="fw-waterfall-label">
                <span className="fw-waterfall-title">{run.label}</span>
                {run.sha && <span className="fw-waterfall-sha">{run.sha}</span>}
              </span>

              <span className="fw-waterfall-track" aria-hidden="true" data-baseline="0">
                {widthPct !== null && (
                  <span
                    className={`fw-waterfall-bar ${tone}`}
                    data-baseline="0"
                    style={{ width: `${widthPct.toFixed(2)}%` }}
                  />
                )}
              </span>

              <span className="fw-waterfall-counts">
                {hasRan ? (
                  <>
                    <span>{run.testsRan} ran</span>
                    {hasFailed && (
                      <>
                        {" · "}
                        <span className={run.testsFailed! > 0 ? "fw-waterfall-failed-count" : undefined}>
                          {run.testsFailed} failed
                        </span>
                      </>
                    )}
                  </>
                ) : (
                  <span className="fw-waterfall-unknown" title="Test counts unavailable">
                    —
                  </span>
                )}
              </span>

              <span className="fw-waterfall-duration">
                {durationText ?? (
                  <span className="fw-waterfall-unknown" title="Duration unavailable">
                    —
                  </span>
                )}
              </span>
            </button>
          );
        })}
      </div>
    </div>
  );
}
