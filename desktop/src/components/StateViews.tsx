import "./stateViews.css";

export interface SkeletonRowListProps {
  rows?: number;
  showMeta?: boolean;
  ariaLabel?: string;
  className?: string;
}

export function SkeletonRowList({
  rows = 5,
  showMeta = true,
  ariaLabel = "Loading items",
  className = "",
}: SkeletonRowListProps) {
  const count = Number.isFinite(rows) ? Math.max(0, Math.floor(rows)) : 0;

  return (
    <div
      className={`fw-skeleton-list ${className}`.trim()}
      role="status"
      aria-busy="true"
      aria-label={ariaLabel}
    >
      {Array.from({ length: count }, (_, idx) => (
        <div
          key={idx}
          className="fw-hairline-row fw-skeleton-row"
          data-testid="fw-skeleton-row"
        >
          <span className="fw-skeleton-bar fw-skeleton-bar--primary" />
          {showMeta ? <span className="fw-skeleton-bar fw-skeleton-bar--meta" /> : null}
        </div>
      ))}
    </div>
  );
}

export function formatSafeErrorMessage(rawMessage: string): string {
  const trimmed = rawMessage.trim();
  if (!trimmed) return "Request failed. Check daemon status or inspect logs.";

  if (
    (trimmed.startsWith("{") && trimmed.endsWith("}")) ||
    (trimmed.startsWith("[") && trimmed.endsWith("]"))
  ) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        const record = parsed as Record<string, unknown>;
        for (const key of ["message", "error", "detail", "reason"]) {
          const candidate = record[key];
          if (typeof candidate === "string" && candidate.trim().length > 0) {
            return candidate.trim();
          }
        }
      }
    } catch {
      // Fall through to safe operational copy
    }
    return "Request failed with an unexpected response. Inspect daemon logs for details.";
  }

  return trimmed;
}

export interface ActionableErrorBannerProps {
  title?: string;
  message: string;
  onRetry?: () => void;
  onCheckDaemon?: () => void;
  onViewLogs?: () => void;
  retryLabel?: string;
  checkDaemonLabel?: string;
  viewLogsLabel?: string;
  className?: string;
}

export function ActionableErrorBanner({
  title = "Operation failed",
  message,
  onRetry,
  onCheckDaemon,
  onViewLogs,
  retryLabel = "Retry",
  checkDaemonLabel = "Check Daemon",
  viewLogsLabel = "View Logs",
  className = "",
}: ActionableErrorBannerProps) {
  const safeMessage = formatSafeErrorMessage(message);
  const hasActions = Boolean(onRetry || onCheckDaemon || onViewLogs);

  return (
    <div className={`fw-error-banner ${className}`.trim()} role="alert">
      <div className="fw-error-banner-head">
        <svg
          className="fw-error-banner-icon"
          width="14"
          height="14"
          viewBox="0 0 14 14"
          fill="none"
          aria-hidden="true"
        >
          <circle cx="7" cy="7" r="5.75" stroke="currentColor" strokeWidth="1.5" />
          <path d="M7 4V7.5" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" />
          <circle cx="7" cy="10" r="0.75" fill="currentColor" />
        </svg>
        <div className="fw-error-banner-copy">
          <h3 className="fw-error-banner-title">{title}</h3>
          <p className="fw-error-banner-message">{safeMessage}</p>
        </div>
      </div>

      {hasActions ? (
        <div className="fw-error-banner-actions">
          {onRetry ? (
            <button
              type="button"
              className="fw-state-btn fw-state-btn--primary"
              onClick={onRetry}
            >
              {retryLabel}
            </button>
          ) : null}
          {onCheckDaemon ? (
            <button type="button" className="fw-state-btn" onClick={onCheckDaemon}>
              {checkDaemonLabel}
            </button>
          ) : null}
          {onViewLogs ? (
            <button type="button" className="fw-state-btn" onClick={onViewLogs}>
              {viewLogsLabel}
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

export interface HonestEmptyStateProps {
  title: string;
  detail?: string;
  actionLabel?: string;
  onAction?: () => void;
  className?: string;
}

export function HonestEmptyState({
  title,
  detail,
  actionLabel,
  onAction,
  className = "",
}: HonestEmptyStateProps) {
  return (
    <div className={`fw-empty-state ${className}`.trim()} role="status">
      <div className="fw-empty-state-head">
        <svg
          className="fw-empty-state-icon"
          width="16"
          height="16"
          viewBox="0 0 16 16"
          fill="none"
          aria-hidden="true"
        >
          <rect
            x="2.25"
            y="3.25"
            width="11.5"
            height="9.5"
            rx="1.5"
            stroke="currentColor"
            strokeWidth="1.5"
          />
          <path d="M2.5 9.5H5.5L6.5 11H9.5L10.5 9.5H13.5" stroke="currentColor" strokeWidth="1.5" />
        </svg>
        <h3 className="fw-empty-state-title">{title}</h3>
      </div>
      {detail ? <p className="fw-empty-state-detail">{detail}</p> : null}
      {actionLabel && onAction ? (
        <button type="button" className="fw-state-btn" onClick={onAction}>
          {actionLabel}
        </button>
      ) : null}
    </div>
  );
}
