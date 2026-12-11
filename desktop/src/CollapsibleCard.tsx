// Universal collapsible card primitive (strictly stacked column layout, persisted minimize/expand)
// and the dismissible + minimizable GUIDE banner positioned above the telemetry strip.
import type { ReactNode } from "react";
import { PUBLIC_BRAND_TITLE } from "./releaseUx";
import type { ExperienceMode } from "./shellState";
import type { DashboardSnapshot } from "./types";

export const GUIDE_CARD_ID = "overview-guide";

export interface CollapsibleCardProps {
  id: string;
  title: string;
  summary?: string;
  headerExtra?: ReactNode;
  minimized: boolean;
  onToggleMinimize: (id: string) => void;
  dismissible?: boolean;
  onDismiss?: () => void;
  className?: string;
  children: ReactNode;
}

export function CollapsibleCard(props: CollapsibleCardProps) {
  const {
    id,
    title,
    summary,
    headerExtra,
    minimized,
    onToggleMinimize,
    dismissible = false,
    onDismiss,
    className = "",
    children,
  } = props;
  const bodyId = `card-body-${id}`;
  return (
    <article
      className={`card fw-collapsible${minimized ? " is-minimized" : ""}${className ? ` ${className}` : ""}`}
      data-min-id={id}
      data-minimized={minimized ? "true" : "false"}
    >
      <div className="fw-card-head">
        <div className="fw-card-head-left">
          <h2 className="fw-card-title">{title}</h2>
          {minimized && summary && <span className="fw-min-summary">{summary}</span>}
        </div>
        <div className="fw-card-head-right">
          {headerExtra}
          <button
            type="button"
            className="fw-icon-btn fw-min-btn"
            aria-expanded={!minimized}
            aria-controls={bodyId}
            aria-label={minimized ? `Expand ${title}` : `Minimize ${title}`}
            title={minimized ? "Expand" : "Minimize"}
            onClick={() => onToggleMinimize(id)}
          >
            {minimized ? "+" : "\u2212"}
          </button>
          {dismissible && onDismiss && (
            <button
              type="button"
              className="fw-icon-btn fw-dismiss-btn"
              aria-label={`Dismiss ${title}`}
              title="Dismiss"
              onClick={onDismiss}
            >
              {"\u00d7"}
            </button>
          )}
        </div>
      </div>
      {!minimized && (
        <div className="fw-card-body" id={bodyId}>
          {children}
        </div>
      )}
    </article>
  );
}

export function guideTextFor(snap: DashboardSnapshot | null, mode: ExperienceMode): string {
  if (snap?.advice && snap.advice.trim().length > 0) {
    return snap.advice.trim();
  }
  if (mode === "new") {
    return `Safe & Guided defaults are active. ${PUBLIC_BRAND_TITLE} tracks usage locally and keeps advanced controls tucked away.`;
  }
  if (mode === "vibe") {
    return "Vibe Coder mode keeps quota meters clean without pace math while routing automatically.";
  }
  return "Pro mode exposes full telemetry, pace math, granular safety hooks, and hardware resource gates.";
}

export interface GuideBannerProps {
  snap: DashboardSnapshot | null;
  mode: ExperienceMode;
  dismissed: boolean;
  minimized: boolean;
  onToggleMinimize: (id: string) => void;
  onDismiss: () => void;
  onRestore: () => void;
}

export function GuideBanner(props: GuideBannerProps) {
  const { snap, mode, dismissed, minimized, onToggleMinimize, onDismiss, onRestore } = props;
  if (dismissed) {
    return (
      <div className="guide-restore-bar" data-guide-state="dismissed">
        <button type="button" className="btn btn-sm guide-restore-btn" onClick={onRestore}>
          Show GUIDE
        </button>
      </div>
    );
  }
  const text = guideTextFor(snap, mode);
  const bodyId = `card-body-${GUIDE_CARD_ID}`;
  return (
    <aside
      className={`guide-banner${minimized ? " is-minimized" : ""}`}
      aria-label={`${PUBLIC_BRAND_TITLE} Guide`}
      data-min-id={GUIDE_CARD_ID}
      data-minimized={minimized ? "true" : "false"}
      data-guide-state={minimized ? "minimized" : "expanded"}
    >
      <div className="guide-banner-main">
        <span className="guide-kicker">GUIDE</span>
        {!minimized && (
          <p className="guide-text" id={bodyId}>
            {text}
          </p>
        )}
        {minimized && <span className="fw-min-summary">Guidance collapsed</span>}
      </div>
      <div className="guide-banner-actions">
        <button
          type="button"
          className="fw-icon-btn fw-min-btn"
          aria-expanded={!minimized}
          aria-controls={bodyId}
          aria-label={minimized ? "Expand GUIDE banner" : "Minimize GUIDE banner"}
          title={minimized ? "Expand" : "Minimize"}
          onClick={() => onToggleMinimize(GUIDE_CARD_ID)}
        >
          {minimized ? "+" : "\u2212"}
        </button>
        <button
          type="button"
          className="fw-icon-btn fw-dismiss-btn"
          aria-label="Dismiss GUIDE banner"
          title="Dismiss GUIDE banner"
          onClick={onDismiss}
        >
          {"\u00d7"}
        </button>
      </div>
    </aside>
  );
}
