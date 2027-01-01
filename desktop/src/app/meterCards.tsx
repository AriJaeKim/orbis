import { memo } from "react";
import { CollapsibleCard } from "../CollapsibleCard";
import { barWidth, BURN_LABEL, PACE_LABEL, paceOf, pct, UNAVAILABLE } from "../format";
import type { ExperienceMode } from "../shellState";
import type { BurnPolicy, MeterRow } from "../types";

export function Stat({ label, value, hint }: { label: string; value: string; hint: string }) {
  return (
    <div className="stat">
      <div className="stat-label">{label}</div>
      <div className="stat-value">{value}</div>
      <div className="stat-hint">{hint}</div>
    </div>
  );
}

function Bar({ label, value }: { label: string; value: number | null }) {
  const width = barWidth(value);
  return (
    <div className="bar-row">
      <div className="bar-label"><span>{label}</span><span>{pct(value)}</span></div>
      <div
        className={`bar${width === null ? " unknown" : ""}`}
        role="meter"
        aria-label={label}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={width ?? undefined}
        aria-valuetext={width === null ? UNAVAILABLE : pct(value)}
      >
        {width !== null && <div style={{ width: `${width}%` }} />}
      </div>
    </div>
  );
}

function MeterCard({
  row,
  even,
  burn,
  resetIn,
  mode,
  minimized,
  onToggleMinimize,
}: {
  row: MeterRow;
  even: number | null;
  burn: BurnPolicy | null;
  resetIn: string;
  mode: ExperienceMode;
  minimized: boolean;
  onToggleMinimize: (id: string) => void;
}) {
  const pace = paceOf(row.week, even);
  const chips = (
    <div className="chips">
      {burn && mode === "pro" && <span className={`chip burn-${burn}`}>{BURN_LABEL[burn]}</span>}
      {mode === "pro" && <span className={`chip pace-${pace}`}>{PACE_LABEL[pace]}</span>}
    </div>
  );
  return (
    <CollapsibleCard
      id={`meter-${row.source}`}
      title={row.name}
      summary={`Weekly ${pct(row.week)} · 5h ${pct(row.five_hour)}`}
      headerExtra={chips}
      minimized={minimized}
      onToggleMinimize={onToggleMinimize}
      className={row.live ? "" : "muted-card"}
    >
      <Bar label="Weekly" value={row.week} />
      <Bar label="5 hours" value={row.five_hour} />
      <div className="card-foot">
        <span>5h reset in {resetIn}</span>
        <span>{row.live ? (row.note ?? "Live") : (row.note ?? "Not live")}</span>
      </div>
    </CollapsibleCard>
  );
}

export const StableMeterCard = memo(MeterCard);
