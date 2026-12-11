import { summarizeThreadsBadge, THREAD_STATUS_META, type ThreadSummaryView } from "./threadsWorkspaceModel";
import { BADGE_PILL_STYLE, DEFAULT_THREADS_DRAWER_ID, STATUS_COLOR, TOGGLE_BUTTON_STYLE } from "./threadsWorkspaceStyles";

export interface ThreadsToggleButtonProps {
  open: boolean;
  threads: readonly ThreadSummaryView[];
  onToggle: () => void;
  onIntent?: () => void;
  controlsId?: string;
  label?: string;
}

/** Accessible toggle button with live working and unread badge counts. */
export function ThreadsToggleButton({
  open,
  threads,
  onToggle,
  onIntent,
  controlsId = DEFAULT_THREADS_DRAWER_ID,
  label = "Threads",
}: ThreadsToggleButtonProps) {
  const badge = summarizeThreadsBadge(threads);
  return (
    <button
      type="button"
      className="btn threads-toggle-btn"
      aria-expanded={open}
      aria-controls={controlsId}
      data-threads-toggle="true"
      onClick={onToggle}
      onMouseEnter={onIntent}
      onFocus={onIntent}
      style={{
        ...TOGGLE_BUTTON_STYLE,
        border: open ? "2px solid var(--accent, currentColor)" : TOGGLE_BUTTON_STYLE.border,
      }}
    >
      <span>{label}</span>
      <span
        className="chip threads-total-badge"
        data-badge="total"
        style={{ ...BADGE_PILL_STYLE, borderColor: "var(--line, currentColor)" }}
      >
        {badge.total}
      </span>
      {badge.workingCount > 0 && (
        <span
          className="badge threads-working-badge"
          data-badge="working"
          style={{ ...BADGE_PILL_STYLE, color: STATUS_COLOR.working }}
        >
          <span aria-hidden="true">{THREAD_STATUS_META.working.symbol}</span>
          <span>{badge.workingCount} working</span>
        </span>
      )}
      {badge.unreadCount > 0 && (
        <span
          className="badge threads-unread-badge"
          data-badge="unread"
          style={{ ...BADGE_PILL_STYLE, color: "var(--info, currentColor)" }}
        >
          {badge.unreadCount} unread
        </span>
      )}
    </button>
  );
}
