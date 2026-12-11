import "./tufteMicroCharts.css";

export interface InlineSparklineProps {
  values: readonly (number | null | undefined)[] | null | undefined;
  evenPaceValue?: number | null;
  max?: number;
  width?: number;
  height?: number;
  label?: string;
  unknownReason?: string;
  className?: string;
}

/**
 * Word-sized Tufte inline sparkline with strict 0-baseline and optional even-pace reference line.
 * Renders an honest muted dash (`—`) when telemetry is empty or unknown; never fabricates `0`.
 */
export function InlineSparkline({
  values,
  evenPaceValue = null,
  max,
  width = 72,
  height = 18,
  label = "Trend sparkline",
  unknownReason = "Telemetry unavailable",
  className,
}: InlineSparklineProps) {
  const valid = (values ?? []).filter(
    (v): v is number => typeof v === "number" && Number.isFinite(v),
  );

  if (valid.length === 0) {
    return (
      <span
        className={`fw-tufte-unknown${className ? ` ${className}` : ""}`}
        title={unknownReason}
        aria-label={`${label}: unavailable`}
      >
        —
      </span>
    );
  }

  const padX = 2;
  const padY = 2;
  const plotW = Math.max(1, width - padX * 2);
  const plotH = Math.max(1, height - padY * 2);
  const hasEvenPace = typeof evenPaceValue === "number" && Number.isFinite(evenPaceValue);

  // Strict 0-baseline: yMin is always 0.
  const yMax = Math.max(
    max ?? 0,
    ...valid.map((v) => Math.max(0, v)),
    hasEvenPace ? Math.max(0, evenPaceValue) : 0,
    1,
  );

  const toY = (v: number): number => {
    const clamped = Math.max(0, Math.min(v, yMax));
    return Number((padY + plotH * (1 - clamped / yMax)).toFixed(2));
  };

  const baselineY = toY(0);
  const points = valid.map((v, i) => {
    const x = valid.length === 1
      ? padX + plotW
      : padX + (i / (valid.length - 1)) * plotW;
    return `${x.toFixed(2)},${toY(v)}`;
  });

  const polylinePoints = valid.length === 1
    ? `${padX.toFixed(2)},${toY(valid[0])} ${points[0]}`
    : points.join(" ");

  const lastX = valid.length === 1 ? padX + plotW : padX + plotW;
  const lastY = toY(valid[valid.length - 1]);
  const paceY = hasEvenPace ? toY(evenPaceValue) : null;

  return (
    <svg
      role="img"
      aria-label={label}
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      className={`fw-sparkline${className ? ` ${className}` : ""}`}
      data-baseline="0"
    >
      <line
        className="fw-sparkline-baseline"
        data-baseline="0"
        x1={padX}
        y1={baselineY}
        x2={width - padX}
        y2={baselineY}
      />
      {paceY !== null && (
        <line
          className="fw-sparkline-pace"
          data-even-pace="true"
          x1={padX}
          y1={paceY}
          x2={width - padX}
          y2={paceY}
        />
      )}
      <polyline className="fw-sparkline-line" points={polylinePoints} />
      <circle className="fw-sparkline-dot" cx={lastX.toFixed(2)} cy={lastY} r="1.75" />
    </svg>
  );
}

export interface EnvelopeBulletGraphProps {
  label: string;
  value: number | null | undefined;
  target: number;
  max: number;
  unit?: string;
  warnAt?: number;
  criticalAt?: number;
  decimals?: number;
  unknownReason?: string;
  className?: string;
}

function formatMetric(value: number, decimals: number): string {
  return Number.isInteger(value) ? String(value) : value.toFixed(decimals);
}

/**
 * Tufte bullet graph for resource envelopes (e.g. fw-daemon RAM 13.99 / 15 MB, VRAM, disk).
 * Enforces strict 0-baseline and renders an honest `—` when `value` is null/unknown.
 */
export function EnvelopeBulletGraph({
  label,
  value,
  target,
  max,
  unit = "",
  warnAt,
  criticalAt,
  decimals = 2,
  unknownReason = "Telemetry unavailable",
  className,
}: EnvelopeBulletGraphProps) {
  const unitSuffix = unit ? ` ${unit}` : "";
  const isKnown = typeof value === "number" && Number.isFinite(value);

  if (!isKnown) {
    return (
      <div className={`fw-bullet${className ? ` ${className}` : ""}`}>
        <div className="fw-bullet-head">
          <span className="fw-bullet-label">{label}</span>
          <span
            className="fw-tufte-unknown"
            title={unknownReason}
            aria-label={`${label}: unavailable`}
          >
            —
          </span>
        </div>
        <div
          className="fw-bullet-track"
          role="meter"
          aria-label={label}
          aria-valuemin={0}
          aria-valuemax={Math.max(max, target, 1)}
          aria-valuetext="Unavailable"
        />
      </div>
    );
  }

  const clampedValue = Math.max(0, value);
  const safeMax = Math.max(max, target, clampedValue, 1);
  const warnThreshold = Math.max(0, Math.min(warnAt ?? target * 0.85, safeMax));
  const critThreshold = Math.max(warnThreshold, Math.min(criticalAt ?? target, safeMax));

  const pctOf = (n: number): number => Math.max(0, Math.min(100, (n / safeMax) * 100));
  const valuePct = pctOf(clampedValue);
  const targetPct = pctOf(target);
  const warnPct = pctOf(warnThreshold);
  const critPct = pctOf(critThreshold);

  const severityClass = clampedValue > critThreshold
    ? "is-bad"
    : clampedValue >= warnThreshold
      ? "is-warn"
      : "is-ok";

  const readout = `${formatMetric(clampedValue, decimals)} / ${formatMetric(target, decimals)}${unitSuffix}`;

  return (
    <div className={`fw-bullet${className ? ` ${className}` : ""}`}>
      <div className="fw-bullet-head">
        <span className="fw-bullet-label">{label}</span>
        <span className="fw-bullet-readout">{readout}</span>
      </div>
      <div
        className="fw-bullet-track"
        role="meter"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={safeMax}
        aria-valuenow={clampedValue}
        aria-valuetext={readout}
      >
        <div
          className="fw-bullet-band fw-bullet-band-ok"
          style={{ left: "0%", width: `${warnPct}%` }}
        />
        <div
          className="fw-bullet-band fw-bullet-band-warn"
          style={{ left: `${warnPct}%`, width: `${Math.max(0, critPct - warnPct)}%` }}
        />
        <div
          className="fw-bullet-band fw-bullet-band-bad"
          style={{ left: `${critPct}%`, width: `${Math.max(0, 100 - critPct)}%` }}
        />
        <div
          className={`fw-bullet-value ${severityClass}`}
          style={{ width: `${valuePct}%` }}
        />
        <div
          className="fw-bullet-target"
          data-target={target}
          title={`Target: ${formatMetric(target, decimals)}${unitSuffix}`}
          style={{ left: `${targetPct}%` }}
        />
      </div>
    </div>
  );
}
