// Collapsible Threads Workspace Drawer
// for the Fleet Watch Desktop & Phone-first UI. Pure/hook-free components so
// they compose cleanly with parent state and test directly via renderToStaticMarkup
// and React element tree inspection without a DOM.

import { DelegatePicker, type DelegatePickerProps } from "./DelegatePicker";
import type { CSSProperties } from "react";
import type { ThreadChange } from "./daemonApi";
import { ThreadActionScope } from "./ThreadActionScope";
import {
  THREAD_STATUS_META,
  filterThreads,
  formatRelativeAge,
  groupThreadsByParent,
  type ThreadFilter,
  type ThreadSummaryView,
} from "./threadsWorkspaceModel";

import { BADGE_PILL_STYLE, DEFAULT_THREADS_DRAWER_ID, STATUS_COLOR, TOGGLE_BUTTON_STYLE } from "./threadsWorkspaceStyles";

export { ThreadsToggleButton, type ThreadsToggleButtonProps } from "./ThreadsToggleButton";
export { DEFAULT_THREADS_DRAWER_ID } from "./threadsWorkspaceStyles";

const FILTERS: ReadonlyArray<{ id: ThreadFilter; label: string }> = [
  { id: "all", label: "All" },
  { id: "active", label: "Active" },
  { id: "completed", label: "Completed" },
  { id: "archived", label: "Archived" },
];

const DRAWER_STYLE: CSSProperties = {
  display: "flex",
  flexDirection: "column",
  gap: "12px",
  padding: "14px",
  borderRadius: "var(--radius, 12px)",
  border: "1px solid var(--line, currentColor)",
  outlineOffset: "2px",
  background: "var(--panel, transparent)",
  color: "var(--text, inherit)",
  width: "100%",
  maxWidth: "380px",
};

const HEADER_ROW_STYLE: CSSProperties = {
  display: "flex",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "8px",
  flexWrap: "wrap",
};

const NEW_THREAD_BUTTON_STYLE: CSSProperties = {
  padding: "6px 12px",
  borderRadius: "8px",
  border: "1px solid var(--accent, currentColor)",
  outlineOffset: "2px",
  background: "var(--accent, transparent)",
  color: "var(--accent-ink, #06231a)",
  fontWeight: 600,
  cursor: "pointer",
};

const FILTER_BAR_STYLE: CSSProperties = {
  display: "flex",
  alignItems: "center",
  gap: "6px",
  flexWrap: "wrap",
};

function filterPillStyle(pressed: boolean): CSSProperties {
  return {
    padding: "4px 10px",
    borderRadius: "999px",
    border: pressed ? "2px solid var(--accent, currentColor)" : "1px solid var(--line, currentColor)",
    outlineOffset: "2px",
    background: pressed ? "var(--panel-2, transparent)" : "transparent",
    color: pressed ? "var(--text, inherit)" : "var(--muted, inherit)",
    fontWeight: pressed ? 600 : 500,
    fontSize: "12px",
    cursor: "pointer",
  };
}

const SEARCH_INPUT_STYLE: CSSProperties = {
  width: "100%",
  padding: "7px 10px",
  borderRadius: "8px",
  border: "1px solid var(--line, currentColor)",
  outlineOffset: "2px",
  background: "var(--panel-2, transparent)",
  color: "var(--text, inherit)",
  fontSize: "13px",
};

const LIST_STYLE: CSSProperties = {
  listStyle: "none",
  margin: 0,
  padding: 0,
  display: "flex",
  flexDirection: "column",
  gap: "8px",
};

const CHILD_LIST_STYLE: CSSProperties = {
  listStyle: "none",
  margin: "6px 0 0 16px",
  padding: "0 0 0 10px",
  borderLeft: "2px solid var(--line, currentColor)",
  display: "flex",
  flexDirection: "column",
  gap: "6px",
};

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

const EMPTY_STYLE: CSSProperties = {
  padding: "16px 12px",
  borderRadius: "10px",
  border: "1px dashed var(--line, currentColor)",
  textAlign: "center",
  color: "var(--muted, inherit)",
  fontSize: "13px",
};

export interface ThreadsWorkspaceDrawerProps extends DelegatePickerProps {
  threads: readonly ThreadSummaryView[];
  selectedThreadId: string | null;
  nowEpochS: number;
  onSelectThread: (threadId: string) => void;
  onCreateThread: () => void;
  onChangeThread?: (id: string, change: ThreadChange) => Promise<void>;
  id?: string;
  open?: boolean;
  filter?: ThreadFilter;
  onFilterChange?: (filter: ThreadFilter) => void;
  searchQuery?: string;
  onSearchChange?: (query: string) => void;
  onLaunchDelegate?: (parentThreadId: string, prompt: string) => void;
  onCancelDelegate?: (delegateId: string) => void;
  delegateDraft?: string;
  onDelegateDraftChange?: (text: string) => void;
  delegateBusy?: boolean;
  statusText?: string | null;
  errorText?: string | null;
}

interface ThreadRowProps {
  thread: ThreadSummaryView;
  selected: boolean;
  isChild: boolean;
  nowEpochS: number;
  onSelect: (threadId: string) => void;
  hasActions?: boolean;
}

function ThreadRow({ thread, selected, isChild, nowEpochS, onSelect, hasActions }: ThreadRowProps) {
  const status = THREAD_STATUS_META[thread.runState] ?? THREAD_STATUS_META.idle;
  const statusColor = STATUS_COLOR[thread.runState] ?? STATUS_COLOR.idle;
  const age = formatRelativeAge(nowEpochS, thread.updatedAtEpochS);
  const messageCount =
    typeof thread.messageCount === "number" &&
    Number.isFinite(thread.messageCount) &&
    thread.messageCount >= 0
      ? Math.floor(thread.messageCount)
      : null;
  const messageLabel =
    messageCount === null ? "Unknown msgs" : `${messageCount} ${messageCount === 1 ? "msg" : "msgs"}`;
  const unread = Number.isFinite(thread.unreadCount) && thread.unreadCount > 0 ? Math.floor(thread.unreadCount) : 0;

  return (
    <button
      type="button"
      className={`threads-item${selected ? " selected" : ""}${isChild ? " child" : ""}`}
      aria-current={selected ? "true" : undefined}
      aria-haspopup={hasActions ? "dialog" : undefined}
      data-thread-id={thread.id}
      data-thread-level={isChild ? "child" : "root"}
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
        {thread.pinned && <span style={BADGE_PILL_STYLE}>Pinned</span>}
        {thread.starred && <span style={BADGE_PILL_STYLE}>Starred</span>}
        <span
          className={`badge thread-status status-${thread.runState}`}
          data-status={thread.runState}
          style={{ ...BADGE_PILL_STYLE, color: statusColor }}
        >
          <span aria-hidden="true">{status.symbol}</span>
          <span>{status.label}</span>
        </span>
      </div>
      <div style={META_ROW_STYLE}>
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
        <span style={PILL_GROUP_STYLE}>
          <span data-message-count={messageCount === null ? "unknown" : messageCount}>{messageLabel}</span>
          <span aria-hidden="true">·</span>
          <span data-relative-age={age}>{age}</span>
          {unread > 0 && (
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
    </button>
  );
}

/** Collapsible T3-style Threads Workspace Drawer. */
export function ThreadsWorkspaceDrawer({
  threads,
  selectedThreadId,
  nowEpochS,
  onSelectThread,
  onCreateThread,
  onChangeThread,
  id = DEFAULT_THREADS_DRAWER_ID,
  open = true,
  filter = "all",
  onFilterChange,
  searchQuery = "",
  onSearchChange,
  delegateTargets, delegateTarget, onTarget,
  onLaunchDelegate,
  onCancelDelegate,
  delegateDraft = "",
  onDelegateDraftChange,
  delegateBusy = false,
  statusText = null,
  errorText = null,
}: ThreadsWorkspaceDrawerProps) {
  if (!open) {
    return null;
  }

  const filtered = filterThreads(threads, filter, searchQuery);
  const groups = groupThreadsByParent(
    filtered.map((thread) => thread.pinned ? { ...thread, parentThreadId: null } : thread),
  ).sort((a, b) => Number(Boolean(b.thread.pinned)) - Number(Boolean(a.thread.pinned)));
  const hasFiltersActive = filter !== "all" || searchQuery.trim().length > 0;
  const selectedThread = selectedThreadId
    ? (threads.find((thread) => thread.id === selectedThreadId) ?? null)
    : null;
  const canLaunchDelegate =
    Boolean(onLaunchDelegate) && (!delegateTarget || !!delegateTarget.model.trim()) &&
    selectedThreadId !== null &&
    delegateDraft.trim().length > 0 &&
    !delegateBusy;

  const list = (
    <>
      {groups.length === 0 ? (
        <div className="empty" role="status" aria-live="polite" data-empty="true" style={EMPTY_STYLE}>
          {hasFiltersActive ? "No threads match your current filter." : "No threads yet."}
        </div>
      ) : (
        <ul role="list" style={LIST_STYLE}>
          {groups.map((group) => (
            <li key={group.thread.id} data-thread-group={group.thread.id}>
              <ThreadRow
                thread={group.thread}
                selected={group.thread.id === selectedThreadId}
                isChild={false}
                nowEpochS={nowEpochS}
                onSelect={onSelectThread}
                hasActions={Boolean(onChangeThread)}
              />
              {group.children.length > 0 && (
                <ul
                  role="list"
                  aria-label={`Child threads of ${group.thread.title}`}
                  data-child-list-for={group.thread.id}
                  style={CHILD_LIST_STYLE}
                >
                  {group.children.map((child) => {
                    const cancellable =
                      Boolean(onCancelDelegate) &&
                      (child.runState === "starting" || child.runState === "working" || child.runState === "waiting");
                    return (
                      <li key={child.id}>
                        <div style={{ display: "flex", alignItems: "center", gap: "6px" }}>
                          <div style={{ flex: 1, minWidth: 0 }}>
                            <ThreadRow
                              thread={child}
                              selected={child.id === selectedThreadId}
                              isChild={true}
                              nowEpochS={nowEpochS}
                              onSelect={onSelectThread}
                              hasActions={Boolean(onChangeThread)}
                            />
                          </div>
                          {cancellable && (
                            <button
                              type="button"
                              className="btn threads-cancel-delegate-btn"
                              data-action="cancel-delegate"
                              data-delegate-id={child.id}
                              aria-label={`Cancel ${child.title}`}
                              onClick={() => onCancelDelegate?.(child.id)}
                              style={{ ...TOGGLE_BUTTON_STYLE, padding: "6px 10px", fontSize: "12px" }}
                            >
                              Cancel
                            </button>
                          )}
                        </div>
                      </li>
                    );
                  })}
                </ul>
              )}
            </li>
          ))}
        </ul>
      )}
    </>
  );

  return (
    <aside
      id={id}
      role="region"
      aria-label="Threads workspace"
      className="threads-workspace-drawer"
      style={DRAWER_STYLE}
    >
      <header style={HEADER_ROW_STYLE}>
        <div>
          <h2 style={{ margin: 0, fontSize: "15px" }}>Threads</h2>
        </div>
        <button
          type="button"
          className="btn primary threads-new-btn"
          data-action="new-thread"
          onClick={onCreateThread}
          style={NEW_THREAD_BUTTON_STYLE}
        >
          + New Thread
        </button>
      </header>

      <div role="group" aria-label="Filter threads" style={FILTER_BAR_STYLE}>
        {FILTERS.map((item) => {
          const pressed = filter === item.id;
          return (
            <button
              key={item.id}
              type="button"
              aria-pressed={pressed}
              data-filter={item.id}
              onClick={() => onFilterChange?.(item.id)}
              style={filterPillStyle(pressed)}
            >
              {item.label}
            </button>
          );
        })}
      </div>

      {onSearchChange && (
        <div>
          <input
            type="search"
            aria-label="Search threads"
            placeholder="Filter by title, provider, model, or category…"
            value={searchQuery}
            onChange={(event) => onSearchChange(event.target.value)}
            style={SEARCH_INPUT_STYLE}
          />
        </div>
      )}

      {statusText && (
        <div className="muted threads-status-text" role="status" style={{ fontSize: "12px" }}>
          {statusText}
        </div>
      )}

      {errorText && (
        <div className="orch-error threads-error-text" role="alert" style={{ fontSize: "12px" }}>
          {errorText}
        </div>
      )}

      {onLaunchDelegate && selectedThreadId && (
        <div className="threads-delegate-launch-bar" style={{ display: "flex", flexDirection: "column", gap: "4px" }}>
          <DelegatePicker delegateTargets={delegateTargets} delegateTarget={delegateTarget} onTarget={onTarget} />
          {selectedThread && (
            <div
              className="muted threads-delegate-parent-title"
              data-delegate-parent-id={selectedThreadId}
              style={{ fontSize: "12px", overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}
            >
              {`Target: ${selectedThread.title}`}
            </div>
          )}
          <div style={{ display: "flex", gap: "6px", alignItems: "center" }}>
            <input
              type="text"
              aria-label="Delegate prompt"
              placeholder={
                selectedThread
                  ? `Delegate task for ${selectedThread.title}…`
                  : "Delegate task for selected thread…"
              }
              value={delegateDraft}
              onChange={(event) => onDelegateDraftChange?.(event.target.value)}
              style={SEARCH_INPUT_STYLE}
            />
            <button
              type="button"
              className="btn threads-launch-delegate-btn"
              data-action="launch-delegate"
              disabled={!canLaunchDelegate}
              onClick={() => {
                if (canLaunchDelegate && selectedThreadId) {
                  onLaunchDelegate(selectedThreadId, delegateDraft.trim());
                }
              }}
              style={TOGGLE_BUTTON_STYLE}
            >
              {delegateBusy ? "Launching…" : "Delegate"}
            </button>
          </div>
        </div>
      )}

      {onChangeThread ? (
        <ThreadActionScope threads={threads} onChangeThread={onChangeThread}>{list}</ThreadActionScope>
      ) : list}
    </aside>
  );
}
