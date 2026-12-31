// Thread rows for the Threads Workspace drawer: compact T3 text rows (default) and the
// earlier card rows (density "cards"). Hook-free so they render via renderToStaticMarkup.

import type { CSSProperties, KeyboardEvent } from "react";
import {
  nextThreadFocusIndex,
  resolveThreadDensityPreset,
  resolveThreadRowOptions,
  type CustomThreadLayout,
  type ThreadDensity,
} from "./threadDensity";
import { HostBadge } from "./HostBadge";
import { THREAD_STATUS_META, formatRelativeAge, type ThreadSummaryView } from "./threadsWorkspaceModel";
import { BADGE_PILL_STYLE, HEADER_ROW_STYLE, STATUS_COLOR } from "./threadsWorkspaceStyles";

function threadCardButtonStyle(selected: boolean, isChild: boolean): CSSProperties {
  return {
    width: "100%",
    textAlign: "left",
    display: "flex",
    flexDirection: "column",
    gap: "6px",
    padding: isChild ? "8px 10px" : "10px 12px",
    borderRadius: "10px",
    border: selected ? "2px solid var(--accent, currentColor)" : "1px solid var(--line, currentColor)",
    outlineOffset: "2px",
    background: selected ? "var(--panel-2, transparent)" : "transparent",
    color: "var(--text, inherit)",
    cursor: "pointer",
  };
}

const META_ROW_STYLE: CSSProperties = {
  display: "flex",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "6px",
  flexWrap: "wrap",
  fontSize: "12px",
  color: "var(--muted, inherit)",
};

const PILL_GROUP_STYLE: CSSProperties = {
  display: "inline-flex",
  alignItems: "center",
  gap: "6px",
  flexWrap: "wrap",
};

export interface ThreadRowProps {
  thread: ThreadSummaryView;
  selected: boolean;
  isChild: boolean;
  nowEpochS: number;
  onSelect: (threadId: string) => void;
  hasActions?: boolean;
  density?: ThreadDensity;
  customLayout?: CustomThreadLayout;
}

export function ThreadRow(props: ThreadRowProps) {
  const preset = resolveThreadDensityPreset(props.density ?? "text", props.customLayout);
  return preset === "cards" ? <ThreadCardRow {...props} /> : <ThreadTextRow {...props} />;
}

/** Arrow/Home/End (and j/k) move focus between thread rows; Enter/Space select natively. */
export function handleThreadListKeyDown(event: KeyboardEvent<HTMLElement>) {
  if (event.altKey || event.ctrlKey || event.metaKey) return;
  const rows = Array.from(event.currentTarget.querySelectorAll<HTMLElement>("button[data-thread-id]"));
  const current = rows.findIndex((row) => row === event.target);
  if (current < 0) return;
  if (event.key === "/") {
    const search = event.currentTarget.closest(".threads-workspace-drawer")
      ?.querySelector<HTMLInputElement>(".threads-search");
    if (search) {
      event.preventDefault();
      search.focus();
    }
    return;
  }
  const next = nextThreadFocusIndex(rows.length, current, event.key);
  if (next === null) return;
  event.preventDefault();
  rows[next]?.focus();
}

function messageCountOf(thread: ThreadSummaryView): number | null {
  return typeof thread.messageCount === "number" &&
    Number.isFinite(thread.messageCount) &&
    thread.messageCount >= 0
    ? Math.floor(thread.messageCount)
    : null;
}

function messageLabelOf(count: number | null): string {
  return count === null ? "Unknown msgs" : `${count} ${count === 1 ? "msg" : "msgs"}`;
}

function unreadOf(thread: ThreadSummaryView): number {
  return Number.isFinite(thread.unreadCount) && thread.unreadCount > 0 ? Math.floor(thread.unreadCount) : 0;
}

/** Compact T3-style row: status dot, title, unread dot, relative age, one muted meta line. */
function ThreadTextRow({ thread, selected, isChild, nowEpochS, onSelect, hasActions, density = "text", customLayout }: ThreadRowProps) {
  const status = THREAD_STATUS_META[thread.runState] ?? THREAD_STATUS_META.idle;
  const runState = THREAD_STATUS_META[thread.runState] ? thread.runState : "idle";
  const statusColor = STATUS_COLOR[thread.runState] ?? STATUS_COLOR.idle;
  const age = formatRelativeAge(nowEpochS, thread.updatedAtEpochS);
  const messageCount = messageCountOf(thread);
  const messageLabel = messageLabelOf(messageCount);
  const unread = unreadOf(thread);
  const rowOpts = resolveThreadRowOptions(density, customLayout);
  const providerModel = `${thread.provider} / ${thread.model}`;
  return (
    <button
      type="button"
      className={`threads-item threads-row${selected ? " selected" : ""}${isChild ? " child" : ""}${rowOpts.showUnread && unread > 0 ? " is-unread" : ""}`}
      aria-current={selected ? "true" : undefined}
      aria-haspopup={hasActions ? "dialog" : undefined}
      data-thread-id={thread.id}
      data-thread-level={isChild ? "child" : "root"}
      data-density={density}
      title={`${thread.title} · ${providerModel} · ${messageLabel}`}
      onClick={() => onSelect(thread.id)}
    >
      <span className="threads-row-line">
        <span
          className={`threads-row-dot thread-status status-${runState}`}
          data-status={thread.runState}
          style={{ color: statusColor }}
        >
          <span aria-hidden="true">{status.symbol}</span>
          <span className="sr-only">{status.label}</span>
        </span>
        <span className="threads-row-title">{thread.title}</span>
        {thread.isMain && <span className="threads-row-tag thread-main-pill" data-main-pill="true">Main</span>}
        {thread.orchestratorProject && <span className="threads-row-tag">Orchestrator · {thread.orchestratorProject}</span>}
        {thread.pinned && <span className="threads-row-tag">Pinned</span>}
        {thread.starred && <span className="threads-row-tag">Starred</span>}
        <HostBadge name={thread.hostName} className="threads-row-tag" />
        {rowOpts.showUnread && unread > 0 && (
          <span className="threads-row-unread thread-unread-pill" data-unread-count={unread}>
            {unread}<span className="sr-only"> unread</span>
          </span>
        )}
        {rowOpts.showAge && <span className="threads-row-age" data-relative-age={age}>{age}</span>}
      </span>
      {rowOpts.showMeta && (
        <span className="threads-row-meta">
          <span className="thread-provider-model" data-provider-model={`${thread.provider}/${thread.model}`}>
            {providerModel}
          </span>
          {thread.category && <span className="thread-category">{` · ${thread.category}`}</span>}
          <span data-message-count={messageCount === null ? "unknown" : messageCount}>{` · ${messageLabel}`}</span>
        </span>
      )}
    </button>
  );
}

function ThreadCardRow({ thread, selected, isChild, nowEpochS, onSelect, hasActions, density = "cards", customLayout }: ThreadRowProps) {
  const status = THREAD_STATUS_META[thread.runState] ?? THREAD_STATUS_META.idle;
  const statusColor = STATUS_COLOR[thread.runState] ?? STATUS_COLOR.idle;
  const age = formatRelativeAge(nowEpochS, thread.updatedAtEpochS);
  const messageCount = messageCountOf(thread);
  const messageLabel = messageLabelOf(messageCount);
  const unread = unreadOf(thread);
  const rowOpts = resolveThreadRowOptions(density, customLayout);
  const showUnreadPill = rowOpts.showUnread && unread > 0;
  const showFooterRow = rowOpts.showMeta || rowOpts.showAge || showUnreadPill;

  return (
    <button
      type="button"
      className={`threads-item${selected ? " selected" : ""}${isChild ? " child" : ""}`}
      aria-current={selected ? "true" : undefined}
      aria-haspopup={hasActions ? "dialog" : undefined}
      data-thread-id={thread.id}
      data-thread-level={isChild ? "child" : "root"}
      data-density={density}
      onClick={() => onSelect(thread.id)}
      style={threadCardButtonStyle(selected, isChild)}
    >
      <div style={HEADER_ROW_STYLE}>
        <span className="strong" style={{ fontWeight: 600 }}>
          {thread.title}
        </span>
        {thread.isMain && (
          <span
            className="badge thread-main-pill"
            data-main-pill="true"
            style={{ ...BADGE_PILL_STYLE, borderColor: "var(--line, currentColor)", color: "var(--muted, inherit)" }}
          >
            Main
          </span>
        )}
        {thread.orchestratorProject && <span style={BADGE_PILL_STYLE}>Orchestrator · {thread.orchestratorProject}</span>}
        {thread.pinned && <span style={BADGE_PILL_STYLE}>Pinned</span>}
        {thread.starred && <span style={BADGE_PILL_STYLE}>Starred</span>}
        <HostBadge name={thread.hostName} className="badge" style={BADGE_PILL_STYLE} />
        <span
          className={`badge thread-status status-${thread.runState}`}
          data-status={thread.runState}
          style={{ ...BADGE_PILL_STYLE, color: statusColor }}
        >
          <span aria-hidden="true">{status.symbol}</span>
          <span>{status.label}</span>
        </span>
      </div>
      {showFooterRow && (
        <div style={META_ROW_STYLE}>
          {rowOpts.showMeta && (
            <span style={PILL_GROUP_STYLE}>
              <span
                className="chip thread-provider-model"
                data-provider-model={`${thread.provider}/${thread.model}`}
                style={{ ...BADGE_PILL_STYLE, borderColor: "var(--line, currentColor)", fontWeight: 500 }}
              >
                {thread.provider} / {thread.model}
              </span>
              {thread.category && (
                <span
                  className="chip thread-category"
                  style={{ ...BADGE_PILL_STYLE, borderColor: "var(--line, currentColor)", fontWeight: 500 }}
                >
                  {thread.category}
                </span>
              )}
            </span>
          )}
          <span style={PILL_GROUP_STYLE}>
            {rowOpts.showMeta && (
              <span data-message-count={messageCount === null ? "unknown" : messageCount}>{messageLabel}</span>
            )}
            {rowOpts.showMeta && rowOpts.showAge && <span aria-hidden="true">·</span>}
            {rowOpts.showAge && <span data-relative-age={age}>{age}</span>}
            {showUnreadPill && (
              <span
                className="badge thread-unread-pill"
                data-unread-count={unread}
                style={{ ...BADGE_PILL_STYLE, color: "var(--info, currentColor)" }}
              >
                {unread} unread
              </span>
            )}
          </span>
        </div>
      )}
    </button>
  );
}
