import { useId, useMemo, useState, type KeyboardEvent } from "react";
import type {
  PrioritizationItem,
  PrioritizationMvpBoardProps,
  PrioritizationPlan,
} from "./types";

export const DEFAULT_TARGET_DAYS = 10;
export const DEFAULT_PARALLEL_AGENTS = 4;
export const MIN_TARGET_DAYS = 3;
export const MAX_TARGET_DAYS = 30;
export const MIN_PARALLEL_AGENTS = 1;
export const MAX_PARALLEL_AGENTS = 16;

export interface ComputePlanOptions {
  targetDays: number;
  parallelAgents: number;
  pinnedIds: string[];
  nowMs?: number;
}

export function clamp(val: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, val));
}

export function computePrioritizationPlan(
  items: PrioritizationItem[],
  options: ComputePlanOptions,
): PrioritizationPlan {
  const days = clamp(
    Math.round(Number(options.targetDays) || DEFAULT_TARGET_DAYS),
    MIN_TARGET_DAYS,
    MAX_TARGET_DAYS,
  );
  const agents = clamp(
    Math.round(Number(options.parallelAgents) || DEFAULT_PARALLEL_AGENTS),
    MIN_PARALLEL_AGENTS,
    MAX_PARALLEL_AGENTS,
  );
  const capacity = days * agents;

  const pinnedSet: Record<string, boolean> = {};
  for (const id of options.pinnedIds) {
    pinnedSet[id] = true;
  }

  // Rank order: user-pinned first, then core essentials by impact/cost, then non-core by impact/cost.
  const ranked = items.slice().sort((a, b) => {
    const pa = pinnedSet[a.id] ? 1 : 0;
    const pb = pinnedSet[b.id] ? 1 : 0;
    if (pa !== pb) return pb - pa;
    if (a.coreEssential !== b.coreEssential) return a.coreEssential ? -1 : 1;
    const ratioA = a.impact / Math.max(1, a.cost);
    const ratioB = b.impact / Math.max(1, b.cost);
    return ratioB - ratioA;
  });

  let used = 0;
  const inMvpIds: Record<string, boolean> = {};
  const inMvp: PrioritizationItem[] = [];
  const deferred: PrioritizationItem[] = [];

  for (const item of ranked) {
    const isPinned = Boolean(pinnedSet[item.id]);
    if (isPinned || used + item.cost <= capacity) {
      used += item.cost;
      inMvpIds[item.id] = true;
      inMvp.push(item);
    } else {
      deferred.push(item);
    }
  }

  const totalWeight = items.reduce((sum, it) => sum + Math.max(0, it.viabilityWeight), 0);
  const earnedWeight = inMvp.reduce((sum, it) => sum + Math.max(0, it.viabilityWeight), 0);
  const overCapacityPenalty =
    used > capacity
      ? Math.min(25, Math.round(((used - capacity) / Math.max(1, capacity)) * 40))
      : 0;
  const viability =
    totalWeight === 0
      ? 100
      : clamp(Math.round((earnedWeight / totalWeight) * 100) - overCapacityPenalty, 0, 100);

  const coreItems = items.filter((it) => it.coreEssential);
  const coreInMvp = coreItems.filter((it) => Boolean(inMvpIds[it.id]));
  const cutCoreItems = coreItems.filter((it) => !inMvpIds[it.id]);

  const baseNow = typeof options.nowMs === "number" ? options.nowMs : Date.now();
  const shipDate = new Date(baseNow + days * 86_400_000);
  const shipDateLabel = shipDate.toLocaleDateString("en-US", {
    month: "short",
    day: "numeric",
    year: "numeric",
    timeZone: "UTC",
  });

  let quotaText = "Quota: Comfortable · Cloud + Local headroom";
  if (used > capacity) {
    quotaText = `Quota: Overloaded (+${used - capacity} agent-days pinned over budget)`;
  } else if (agents >= 12) {
    quotaText = "Quota: Heavy Fleet · Enable Local GPU + Max-Usage spillover";
  } else if (agents >= 7) {
    quotaText = "Quota: Tight · Auto-Spillover to Local compute recommended";
  }

  return {
    days,
    agents,
    capacity,
    used,
    inMvp,
    deferred,
    inMvpIds,
    pinnedSet,
    viability,
    coreTotal: coreItems.length,
    coreIncluded: coreInMvp.length,
    cutCoreItems,
    shipDateLabel,
    quotaText,
  };
}

export interface PrioritizationMvpBoardViewProps {
  items: PrioritizationItem[];
  plan: PrioritizationPlan;
  sliderIdPrefix: string;
  selectedId: string | null;
  agentModeLabel?: string | null;
  minimized: boolean;
  onChangeDays: (days: number) => void;
  onChangeAgents: (agents: number) => void;
  onSelectItem: (itemId: string) => void;
  onTogglePin: (itemId: string) => void;
  onReset: () => void;
  onToggleMinimize: () => void;
}

const SVG_W = 640;
const SVG_H = 340;
const PAD_L = 56;
const PAD_R = 24;
const PAD_T = 26;
const PAD_B = 40;
const PLOT_W = SVG_W - PAD_L - PAD_R;
const PLOT_H = SVG_H - PAD_T - PAD_B;
const MID_X = PAD_L + PLOT_W / 2;
const MID_Y = PAD_T + PLOT_H / 2;

const toSvgX = (effort: number) => PAD_L + (clamp(effort, 4, 96) / 100) * PLOT_W;
const toSvgY = (impact: number) => PAD_T + ((100 - clamp(impact, 4, 96)) / 100) * PLOT_H;

/** Hook-free presentation component for direct rendering and deterministic unit testing. */
export function PrioritizationMvpBoardView({
  items,
  plan,
  sliderIdPrefix,
  selectedId,
  agentModeLabel,
  minimized,
  onChangeDays,
  onChangeAgents,
  onSelectItem,
  onTogglePin,
  onReset,
  onToggleMinimize,
}: PrioritizationMvpBoardViewProps) {
  const daysSliderId = `${sliderIdPrefix}-days`;
  const agentsSliderId = `${sliderIdPrefix}-agents`;
  const statusTier =
    plan.viability >= 80
      ? { label: "Viable MVP", tone: "ok" as const }
      : plan.viability >= 60
        ? { label: "At Risk", tone: "amber" as const }
        : { label: "Critical Gap", tone: "danger" as const };

  const selectedItem = items.find((it) => it.id === selectedId) ?? items[0] ?? null;
  const selInMvp = selectedItem ? Boolean(plan.inMvpIds[selectedItem.id]) : false;
  const selPinned = selectedItem ? Boolean(plan.pinnedSet[selectedItem.id]) : false;

  const capRatio = clamp(plan.capacity / 82, 0.15, 1);
  const cutX1 = PAD_L + PLOT_W * Math.min(0.95, 0.2 + capRatio * 0.75);
  const cutY1 = PAD_T;
  const cutX2 = PAD_L;
  const cutY2 = PAD_T + PLOT_H * Math.min(0.95, 0.25 + capRatio * 0.7);

  const agentsText = agentModeLabel
    ? `${plan.agents} ${plan.agents === 1 ? "agent" : "agents"} (${agentModeLabel})`
    : `${plan.agents} ${plan.agents === 1 ? "agent" : "agents"}`;

  const cutCoreText =
    plan.cutCoreItems.length > 0
      ? plan.cutCoreItems.map((it) => `${it.title} (${it.category})`).join(", ")
      : "pinned scope exceeds available capacity";

  const onNodeKeyDown = (itemId: string) => (e: KeyboardEvent<SVGGElement>) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      onSelectItem(itemId);
    }
  };

  return (
    <section
      className={`fw-timeline-panel prio-panel${minimized ? " is-minimized" : ""}`}
      data-min-id="timeline-prio"
      aria-label="Prioritization and MVP Timeline"
    >
      <div className="fw-timeline-head">
        <div className="fw-timeline-head-main">
          <div className="fw-timeline-title">
            <span className={`fw-tl-led ${statusTier.tone}`} aria-hidden="true" />
            <span>Prioritization &amp; MVP Timeline</span>
          </div>
          <p className="fw-timeline-sub">
            Click any node or list row to inspect or pin in MVP. Adjust Ship Window &amp; Parallel Agents to test your cut-line.
          </p>
        </div>
        <div className="fw-timeline-head-right">
          <span className={`fw-tl-tag ${statusTier.tone}`} data-testid="prio-viability-badge">
            {statusTier.label} · {plan.viability}%
          </span>
          <button
            className="fw-tl-mini-btn"
            type="button"
            data-prio-action="reset"
            title="Reset sliders and pins to defaults"
            onClick={onReset}
          >
            Reset
          </button>
          <button
            className="fw-tl-min-btn"
            type="button"
            data-min-target="timeline-prio"
            aria-expanded={!minimized}
            aria-label="Minimize Prioritization and MVP Timeline"
            title={minimized ? "Expand" : "Minimize"}
            onClick={onToggleMinimize}
          >
            {minimized ? "+" : "−"}
          </button>
        </div>
      </div>

      {!minimized && (
        <>
          <div className="prio-controls-grid">
            <div className="prio-slider-card">
              <div className="prio-slider-top">
                <label className="prio-slider-label" htmlFor={daysSliderId}>
                  Target Ship Window
                </label>
                <span className="prio-slider-val" data-testid="prio-days-val">
                  {plan.days} {plan.days === 1 ? "day" : "days"}
                </span>
              </div>
              <input
                className="prio-range"
                id={daysSliderId}
                type="range"
                min={MIN_TARGET_DAYS}
                max={MAX_TARGET_DAYS}
                step={1}
                value={plan.days}
                aria-label="Target Ship Window in days"
                onChange={(e) => onChangeDays(Number(e.target.value))}
              />
              <div className="prio-slider-bounds">
                <span>3d sprint</span>
                <span>10d target</span>
                <span>30d runway</span>
              </div>
            </div>

            <div className="prio-slider-card">
              <div className="prio-slider-top">
                <label className="prio-slider-label" htmlFor={agentsSliderId}>
                  Parallel Agents
                </label>
                <span className="prio-slider-val" data-testid="prio-agents-val">
                  {agentsText}
                </span>
              </div>
              <input
                className="prio-range"
                id={agentsSliderId}
                type="range"
                min={MIN_PARALLEL_AGENTS}
                max={MAX_PARALLEL_AGENTS}
                step={1}
                value={plan.agents}
                aria-label="Parallel Agents count"
                onChange={(e) => onChangeAgents(Number(e.target.value))}
              />
              <div className="prio-slider-bounds">
                <span>1 solo</span>
                <span>4 balanced</span>
                <span>16 fleet</span>
              </div>
            </div>
          </div>

          <div className="prio-metrics-strip">
            <div className="prio-metric-box">
              <span className="prio-metric-label">Product Viability Score</span>
              <div className="prio-metric-val">
                <span data-testid="prio-score-pct">{plan.viability}%</span>
                <span className={`fw-tl-tag ${statusTier.tone}`}>{statusTier.label}</span>
              </div>
              <span className="prio-metric-sub">
                {plan.coreIncluded} / {plan.coreTotal} core MVP essentials in scope
              </span>
            </div>

            <div className="prio-metric-box">
              <span className="prio-metric-label">MVP Capacity Budget</span>
              <div className="prio-metric-val" data-testid="prio-capacity-val">
                {plan.used} / {plan.capacity} agent-days
              </div>
              <span className="prio-metric-sub">
                In MVP ({plan.inMvp.length}) · Deferred to v1.1 ({plan.deferred.length})
              </span>
            </div>

            <div className="prio-metric-box">
              <span className="prio-metric-label">Projected Ship &amp; Quota</span>
              <div className="prio-metric-val">{plan.shipDateLabel}</div>
              <span className="prio-metric-sub">{plan.quotaText}</span>
            </div>
          </div>

          {plan.viability < 60 && (
            <div className="prio-alert" role="alert" aria-live="assertive">
              <span className="prio-alert-badge">MVP AT RISK</span>
              <div>
                Viability dropped to {plan.viability}% (&lt; 60%). Critical MVP item cut: {cutCoreText}.
                Extend Target Ship Window, raise Parallel Agents, or pin the item in MVP.
              </div>
            </div>
          )}

          <div className="prio-main-grid">
            <div className="prio-svg-card" data-testid="prio-chart-box">
              <svg
                className="prio-svg"
                viewBox={`0 0 ${SVG_W} ${SVG_H}`}
                role="img"
                aria-label="2D Prioritization Graph plotting Effort versus Product Impact with MVP cut-line"
              >
                <rect
                  x={PAD_L}
                  y={PAD_T}
                  width={PLOT_W}
                  height={PLOT_H}
                  rx={6}
                  fill="var(--fw-tl-bg-card)"
                  stroke="var(--fw-tl-line-strong)"
                  strokeWidth={1}
                />
                <rect
                  x={PAD_L}
                  y={PAD_T}
                  width={PLOT_W / 2}
                  height={PLOT_H / 2}
                  fill="var(--fw-tl-ok-soft)"
                  opacity={0.45}
                />
                <rect
                  x={MID_X}
                  y={PAD_T}
                  width={PLOT_W / 2}
                  height={PLOT_H / 2}
                  fill="var(--fw-tl-accent-soft)"
                  opacity={0.4}
                />
                <line
                  x1={MID_X}
                  y1={PAD_T}
                  x2={MID_X}
                  y2={PAD_T + PLOT_H}
                  stroke="var(--fw-tl-line-strong)"
                  strokeWidth={1}
                  strokeDasharray="4 4"
                />
                <line
                  x1={PAD_L}
                  y1={MID_Y}
                  x2={PAD_L + PLOT_W}
                  y2={MID_Y}
                  stroke="var(--fw-tl-line-strong)"
                  strokeWidth={1}
                  strokeDasharray="4 4"
                />

                <text
                  x={PAD_L + 10}
                  y={PAD_T + 17}
                  fill="var(--fw-tl-ok)"
                  fontFamily="var(--fw-tl-font-mono)"
                  fontSize={10}
                  fontWeight={700}
                  letterSpacing="0.06em"
                >
                  QUICK WINS
                </text>
                <text
                  x={PAD_L + PLOT_W - 10}
                  y={PAD_T + 17}
                  textAnchor="end"
                  fill="var(--fw-tl-accent)"
                  fontFamily="var(--fw-tl-font-mono)"
                  fontSize={10}
                  fontWeight={700}
                  letterSpacing="0.06em"
                >
                  MVP CORE
                </text>
                <text
                  x={PAD_L + 10}
                  y={PAD_T + PLOT_H - 9}
                  fill="var(--fw-tl-ink-3)"
                  fontFamily="var(--fw-tl-font-mono)"
                  fontSize={10}
                  fontWeight={700}
                  letterSpacing="0.06em"
                >
                  LATER
                </text>
                <text
                  x={PAD_L + PLOT_W - 10}
                  y={PAD_T + PLOT_H - 9}
                  textAnchor="end"
                  fill="var(--fw-tl-amber)"
                  fontFamily="var(--fw-tl-font-mono)"
                  fontSize={10}
                  fontWeight={700}
                  letterSpacing="0.06em"
                >
                  STRATEGIC
                </text>

                <line
                  x1={cutX2}
                  y1={cutY2}
                  x2={cutX1}
                  y2={cutY1}
                  stroke="var(--fw-tl-amber)"
                  strokeWidth={1.6}
                  strokeDasharray="6 4"
                  opacity={0.85}
                />
                <text
                  x={cutX1 - 6}
                  y={cutY1 + 31}
                  textAnchor="end"
                  fill="var(--fw-tl-amber)"
                  fontFamily="var(--fw-tl-font-mono)"
                  fontSize={9.5}
                  fontWeight={700}
                >
                  MVP CUT-LINE ({plan.capacity}d)
                </text>

                <text
                  x={PAD_L + PLOT_W / 2}
                  y={SVG_H - 10}
                  textAnchor="middle"
                  fill="var(--fw-tl-ink-2)"
                  fontFamily="var(--fw-tl-font-mono)"
                  fontSize={10.5}
                >
                  Effort / Time (Low → High)
                </text>
                <text
                  x={16}
                  y={PAD_T + PLOT_H / 2}
                  textAnchor="middle"
                  fill="var(--fw-tl-ink-2)"
                  fontFamily="var(--fw-tl-font-mono)"
                  fontSize={10.5}
                  transform={`rotate(-90 16 ${PAD_T + PLOT_H / 2})`}
                >
                  Product Impact / Viability (Low → High)
                </text>

                {items.map((item) => {
                  const cx = toSvgX(item.effort);
                  const cy = toSvgY(item.impact);
                  const isInMvp = Boolean(plan.inMvpIds[item.id]);
                  const isPinned = Boolean(plan.pinnedSet[item.id]);
                  const isSelected = selectedItem?.id === item.id;
                  const fillCol = isInMvp
                    ? item.coreEssential
                      ? "var(--fw-tl-ok)"
                      : "var(--fw-tl-accent)"
                    : "var(--fw-tl-bg-card)";
                  const strokeCol = isPinned
                    ? "var(--fw-tl-amber)"
                    : isInMvp
                      ? "var(--fw-tl-ink)"
                      : item.coreEssential
                        ? "var(--fw-tl-danger)"
                        : "var(--fw-tl-ink-2)";
                  const labelAnchor = item.effort > 68 ? "end" : "start";
                  const labelDx = item.effort > 68 ? -14 : 14;
                  const statusText = isInMvp ? "In MVP" : "Deferred to v1.1";
                  const d = 10;
                  const diamondPts = `${cx.toFixed(1)},${(cy - d).toFixed(1)} ${(cx + d).toFixed(1)},${cy.toFixed(1)} ${cx.toFixed(1)},${(cy + d).toFixed(1)} ${(cx - d).toFixed(1)},${cy.toFixed(1)}`;

                  return (
                    <g
                      key={item.id}
                      className="prio-node"
                      role="button"
                      tabIndex={0}
                      data-prio-node={item.id}
                      aria-pressed={isSelected}
                      aria-label={`${item.title} — ${statusText}, effort ${item.cost} agent-days. Click to inspect or pin.`}
                      onClick={() => onSelectItem(item.id)}
                      onKeyDown={onNodeKeyDown(item.id)}
                    >
                      <circle
                        className="prio-node-focus"
                        cx={cx}
                        cy={cy}
                        r={16}
                        fill="none"
                        stroke="var(--fw-tl-accent)"
                        strokeWidth={1.8}
                        opacity={isSelected ? 0.95 : 0}
                      />
                      {isInMvp ? (
                        <>
                          {isPinned && (
                            <circle
                              cx={cx}
                              cy={cy}
                              r={13}
                              fill="none"
                              stroke="var(--fw-tl-amber)"
                              strokeWidth={1.6}
                            />
                          )}
                          <circle
                            cx={cx}
                            cy={cy}
                            r={9.5}
                            fill={fillCol}
                            stroke={strokeCol}
                            strokeWidth={1.8}
                          />
                          <circle cx={cx} cy={cy} r={2.6} fill="var(--fw-tl-bg-well)" />
                        </>
                      ) : (
                        <>
                          <polygon
                            points={diamondPts}
                            fill={fillCol}
                            stroke={strokeCol}
                            strokeWidth={1.8}
                            strokeDasharray="3.5 2"
                          />
                          <line
                            x1={cx - 3.2}
                            y1={cy - 3.2}
                            x2={cx + 3.2}
                            y2={cy + 3.2}
                            stroke={strokeCol}
                            strokeWidth={1.4}
                          />
                          <line
                            x1={cx + 3.2}
                            y1={cy - 3.2}
                            x2={cx - 3.2}
                            y2={cy + 3.2}
                            stroke={strokeCol}
                            strokeWidth={1.4}
                          />
                        </>
                      )}
                      <text
                        className={`prio-node-label${isInMvp ? "" : " is-deferred"}`}
                        x={cx + labelDx}
                        y={cy + 3.5}
                        textAnchor={labelAnchor}
                      >
                        {item.title}
                        {isPinned ? " [Pinned]" : ""}
                      </text>
                    </g>
                  );
                })}
              </svg>

              <div className="prio-legend">
                <div className="prio-legend-items">
                  <span className="prio-legend-chip">
                    <svg width={14} height={14} viewBox="0 0 14 14" aria-hidden="true">
                      <circle cx={7} cy={7} r={5} fill="var(--fw-tl-ok)" stroke="var(--fw-tl-ink)" strokeWidth={1.4} />
                    </svg>
                    <span>In MVP (Solid Circle)</span>
                  </span>
                  <span className="prio-legend-chip">
                    <svg width={14} height={14} viewBox="0 0 14 14" aria-hidden="true">
                      <polygon
                        points="7,1.5 12.5,7 7,12.5 1.5,7"
                        fill="var(--fw-tl-bg-card)"
                        stroke="var(--fw-tl-ink-2)"
                        strokeWidth={1.3}
                        strokeDasharray="2.2 1.6"
                      />
                    </svg>
                    <span>Deferred v1.1 (Dashed Diamond)</span>
                  </span>
                  <span className="prio-legend-chip">
                    <svg width={14} height={14} viewBox="0 0 14 14" aria-hidden="true">
                      <circle cx={7} cy={7} r={5.5} fill="none" stroke="var(--fw-tl-amber)" strokeWidth={1.5} />
                      <circle cx={7} cy={7} r={2.8} fill="var(--fw-tl-amber)" />
                    </svg>
                    <span>Pinned in MVP</span>
                  </span>
                </div>
                <span className="prio-detail-meta">Click node to inspect / pin</span>
              </div>
            </div>

            {/* Selected item inspector sits cleanly inside the lower list column (NOT inside the chart box). */}
            <div className="prio-lists-col" data-testid="prio-lists-col">
              {selectedItem && (
                <div
                  className="prio-detail-bar"
                  data-testid="prio-inspector"
                  aria-label="Selected priority item inspector"
                >
                  <div className="prio-detail-copy">
                    <strong>{selectedItem.title}</strong>{" "}
                    <span className="prio-detail-meta">
                      ({selectedItem.category} · {selectedItem.cost}d · Impact {selectedItem.impact})
                    </span>
                    <div className="prio-detail-summary">{selectedItem.summary}</div>
                  </div>
                  <div className="prio-detail-actions">
                    <span className={`fw-tl-tag ${selInMvp ? "ok" : "amber"}`}>
                      {selInMvp ? "In MVP" : "Deferred v1.1"}
                    </span>
                    <button
                      className={`fw-tl-mini-btn${selPinned ? " is-accent" : ""}`}
                      type="button"
                      data-prio-pin={selectedItem.id}
                      aria-pressed={selPinned}
                      onClick={() => onTogglePin(selectedItem.id)}
                    >
                      {selPinned ? "Unpin from MVP" : "Pin in MVP"}
                    </button>
                  </div>
                </div>
              )}

              <div className="prio-list-box" data-testid="prio-in-mvp-box">
                <div className="prio-list-head">
                  <span>In MVP ({plan.inMvp.length})</span>
                  <span className="prio-detail-meta" style={{ color: "var(--fw-tl-ok)" }}>
                    Fits cut-line
                  </span>
                </div>
                <div className="prio-list-items">
                  {plan.inMvp.length === 0 ? (
                    <div className="prio-empty-note">No items fit — increase days or agents.</div>
                  ) : (
                    plan.inMvp.map((it) => {
                      const isPinned = Boolean(plan.pinnedSet[it.id]);
                      const isSel = selectedItem?.id === it.id;
                      return (
                        <button
                          key={it.id}
                          type="button"
                          className={`prio-item-row${isSel ? " is-selected" : ""}`}
                          data-prio-list-item={it.id}
                          aria-pressed={isSel}
                          onClick={() => onSelectItem(it.id)}
                        >
                          <span className="prio-item-title">
                            <span>{it.title}</span>
                            {isPinned && (
                              <span className="prio-pin-badge" title="Pinned in MVP">
                                <svg
                                  width={11}
                                  height={11}
                                  viewBox="0 0 16 16"
                                  fill="none"
                                  stroke="currentColor"
                                  strokeWidth={1.6}
                                  strokeLinecap="round"
                                  strokeLinejoin="round"
                                  aria-hidden="true"
                                >
                                  <path d="M5.5 2.5h5l-1 4.5 2 2v1.5h-3v3l-.5 1-.5-1v-3h-3V9l2-2-1-4.5Z" />
                                </svg>
                                <span>Pinned</span>
                              </span>
                            )}
                          </span>
                          <span className="prio-item-meta">
                            {it.coreEssential && <span className="prio-core-dot">CORE</span>}
                            <span>{it.cost}d</span>
                          </span>
                        </button>
                      );
                    })
                  )}
                </div>
              </div>

              <div className="prio-list-box" data-testid="prio-deferred-box">
                <div className="prio-list-head">
                  <span>Deferred to v1.1 ({plan.deferred.length})</span>
                  <span className="prio-detail-meta">Outside capacity</span>
                </div>
                <div className="prio-list-items">
                  {plan.deferred.length === 0 ? (
                    <div className="prio-empty-note">All items fit inside your MVP window.</div>
                  ) : (
                    plan.deferred.map((it) => {
                      const isSel = selectedItem?.id === it.id;
                      return (
                        <button
                          key={it.id}
                          type="button"
                          className={`prio-item-row is-deferred${isSel ? " is-selected" : ""}`}
                          data-prio-list-item={it.id}
                          aria-pressed={isSel}
                          onClick={() => onSelectItem(it.id)}
                        >
                          <span className="prio-item-title">{it.title}</span>
                          <span className="prio-item-meta">
                            {it.coreEssential && <span className="prio-core-dot is-cut">CORE</span>}
                            <span>{it.cost}d</span>
                          </span>
                        </button>
                      );
                    })
                  )}
                </div>
              </div>
            </div>
          </div>
        </>
      )}
    </section>
  );
}

export function PrioritizationMvpBoard({
  items,
  initialTargetDays = DEFAULT_TARGET_DAYS,
  initialParallelAgents = DEFAULT_PARALLEL_AGENTS,
  initialPinnedIds = [],
  initialSelectedId,
  agentModeLabel = null,
  nowMs,
  minimized: controlledMinimized,
  defaultMinimized = false,
  onToggleMinimize,
  onPlanChange,
  onSelectItem,
  onTogglePin,
}: PrioritizationMvpBoardProps) {
  const sliderIdPrefix = useId();
  const [targetDays, setTargetDays] = useState(initialTargetDays);
  const [parallelAgents, setParallelAgents] = useState(initialParallelAgents);
  const [pinnedIds, setPinnedIds] = useState<string[]>(initialPinnedIds);
  const [selectedId, setSelectedId] = useState<string | null>(
    initialSelectedId ?? items[0]?.id ?? null,
  );
  const [internalMinimized, setInternalMinimized] = useState(defaultMinimized);
  const minimized = controlledMinimized ?? internalMinimized;

  const plan = useMemo(
    () =>
      computePrioritizationPlan(items, {
        targetDays,
        parallelAgents,
        pinnedIds,
        nowMs,
      }),
    [items, targetDays, parallelAgents, pinnedIds, nowMs],
  );

  const handleDaysChange = (nextDays: number) => {
    setTargetDays(nextDays);
    if (onPlanChange) {
      onPlanChange(
        computePrioritizationPlan(items, {
          targetDays: nextDays,
          parallelAgents,
          pinnedIds,
          nowMs,
        }),
      );
    }
  };

  const handleAgentsChange = (nextAgents: number) => {
    setParallelAgents(nextAgents);
    if (onPlanChange) {
      onPlanChange(
        computePrioritizationPlan(items, {
          targetDays,
          parallelAgents: nextAgents,
          pinnedIds,
          nowMs,
        }),
      );
    }
  };

  const handleSelectItem = (itemId: string) => {
    setSelectedId(itemId);
    onSelectItem?.(itemId);
  };

  const handleTogglePin = (itemId: string) => {
    const currentlyPinned = pinnedIds.includes(itemId);
    const nextPinned = currentlyPinned
      ? pinnedIds.filter((id) => id !== itemId)
      : [...pinnedIds, itemId];
    setPinnedIds(nextPinned);
    setSelectedId(itemId);
    onTogglePin?.(itemId, !currentlyPinned);
    if (onPlanChange) {
      onPlanChange(
        computePrioritizationPlan(items, {
          targetDays,
          parallelAgents,
          pinnedIds: nextPinned,
          nowMs,
        }),
      );
    }
  };

  const handleReset = () => {
    setTargetDays(initialTargetDays);
    setParallelAgents(initialParallelAgents);
    setPinnedIds(initialPinnedIds);
    setSelectedId(initialSelectedId ?? items[0]?.id ?? null);
    if (onPlanChange) {
      onPlanChange(
        computePrioritizationPlan(items, {
          targetDays: initialTargetDays,
          parallelAgents: initialParallelAgents,
          pinnedIds: initialPinnedIds,
          nowMs,
        }),
      );
    }
  };

  const handleToggleMinimize = () => {
    const next = !minimized;
    if (controlledMinimized === undefined) {
      setInternalMinimized(next);
    }
    onToggleMinimize?.(next);
  };

  return (
    <PrioritizationMvpBoardView
      items={items}
      plan={plan}
      sliderIdPrefix={sliderIdPrefix}
      selectedId={selectedId}
      agentModeLabel={agentModeLabel}
      minimized={minimized}
      onChangeDays={handleDaysChange}
      onChangeAgents={handleAgentsChange}
      onSelectItem={handleSelectItem}
      onTogglePin={handleTogglePin}
      onReset={handleReset}
      onToggleMinimize={handleToggleMinimize}
    />
  );
}
