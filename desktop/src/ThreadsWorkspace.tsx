// Collapsible Threads Workspace Drawer
// for the Fleet Watch Desktop & Phone-first UI. Pure/hook-free components so
// they compose cleanly with parent state and test directly via renderToStaticMarkup
// and React element tree inspection without a DOM.

import { DelegatePicker, type DelegatePickerProps } from "./DelegatePicker";
import type { CSSProperties } from "react";
import { PeerThreads } from "./components/PeerThreads";
import { HostBadge } from "./HostBadge";
import type { ThreadChange } from "./daemonApi";
import { WindowedList } from "./chatViewport";
import { ThreadActionScope } from "./ThreadActionScope";
import { isChildLinkId } from "./threadChildLinks";
import {
  filterThreads,
  groupThreadsByParent,
  threadPinRank,
  type ThreadFilter,
  type ThreadSummaryView,
} from "./threadsWorkspaceModel";

import {
  THREAD_DENSITY_LABEL,
  resolveThreadDensityPreset,
  type CustomThreadLayout,
  type ThreadDensity,
} from "./threadDensity";
import { ThreadDensityToggle } from "./ThreadDensityToggle";
import { ThreadRow, handleThreadListKeyDown } from "./ThreadsWorkspaceRows";
import "./threadTextLayout.css";
import { DEFAULT_THREADS_DRAWER_ID, HEADER_ROW_STYLE, TOGGLE_BUTTON_STYLE } from "./threadsWorkspaceStyles";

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
  /** Row density: "text" (default) = compact T3 rows, "cards" = card rows, "custom" = editable named layout. */
  density?: ThreadDensity;
  onDensityChange?: (density: ThreadDensity) => void;
  customLayout?: CustomThreadLayout;
  onCustomLayoutChange?: (layout: CustomThreadLayout) => void;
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
  density = "text",
  onDensityChange,
  customLayout,
  onCustomLayoutChange,
}: ThreadsWorkspaceDrawerProps) {
  if (!open) {
    return null;
  }

  const query = searchQuery.trim().toLowerCase();
  const matches = new Set(filterThreads(threads, filter, query));
  const filtered = query ? filterThreads(threads, filter).filter(thread =>
    matches.has(thread) || thread.hostName?.toLowerCase().includes(query)) : [...matches];
  const ranked = groupThreadsByParent(
    filtered.map((thread) => thread.pinned ? { ...thread, parentThreadId: null } : thread),
  ).sort((a, b) => threadPinRank(b.thread) - threadPinRank(a.thread));
  // Group after pinning and nesting. A remote child stays with its parent and keeps its own host badge.
  const computers = new Map<string, typeof ranked>();
  for (const group of ranked) {
    const name = group.thread.hostName?.trim() || "";
    const rows = computers.get(name);
    if (rows) rows.push(group);
    else computers.set(name, [group]);
  }
  const keep = new Set<string>();
  const groups = Array.from(computers, ([name, rows]) => {
    const selected = rows.find(g => g.thread.id === selectedThreadId || g.children.some(c => c.id === selectedThreadId));
    if (selected) {
      keep.add(selected.thread.id);
      keep.add(rows[0].thread.id);
    }
    return rows.map((group, index) => ({ ...group, heading: index === 0 ? name || "Computer unknown" : null }));
  }).flat();
  const hasFiltersActive = filter !== "all" || searchQuery.trim().length > 0;
  const selectedThread = selectedThreadId
    ? (threads.find((thread) => thread.id === selectedThreadId) ?? null)
    : null;
  const canLaunchDelegate =
    Boolean(onLaunchDelegate) && (!delegateTarget || !!delegateTarget.model.trim()) &&
    selectedThreadId !== null &&
    delegateDraft.trim().length > 0 &&
    !delegateBusy;

  const preset = resolveThreadDensityPreset(density, customLayout);
  const text = preset === "text";
  const layoutName = density === "custom" ? (customLayout?.name ?? "Custom") : THREAD_DENSITY_LABEL[density];
  const list = (
    <>
      {groups.length === 0 ? (
        <div className="empty" role="status" aria-live="polite" data-empty="true" style={EMPTY_STYLE}>
          {hasFiltersActive ? "No threads match your current filter." : "No threads yet."}
        </div>
      ) : (
        <WindowedList
          keep={keep}
          role="list"
          aria-label="Threads"
          className="threads-list"
          data-keyboard-nav="true"
          onKeyDown={handleThreadListKeyDown}
          style={text ? undefined : LIST_STYLE}
        >
          {groups.map((group) => (
            <li key={group.thread.id} data-thread-group={group.thread.id}>
              {group.heading && <h3 style={{ margin: "6px 0", fontSize: "13px", overflowWrap: "anywhere" }}>
                {group.heading}
              </h3>}
              <ThreadRow
                thread={group.thread}
                selected={group.thread.id === selectedThreadId}
                isChild={false}
                nowEpochS={nowEpochS}
                onSelect={onSelectThread}
                hasActions={Boolean(onChangeThread)}
                density={density}
                customLayout={customLayout}
              />
              {group.children.length > 0 && (
                <WindowedList
                  step={30}
                  keep={new Set(selectedThreadId ? [selectedThreadId] : [])}
                  role="list"
                  aria-label={`Child threads of ${group.thread.title}`}
                  data-child-list-for={group.thread.id}
                  className="threads-child-list"
                  style={text ? undefined : CHILD_LIST_STYLE}
                >
                  {group.children.map((child) => {
                    const cancellable =
                      Boolean(onCancelDelegate) && !isChildLinkId(child.id) &&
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
                              density={density}
                              customLayout={customLayout}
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
                </WindowedList>
              )}
            </li>
          ))}
        </WindowedList>
      )}
    </>
  );

  return (
    <aside
      id={id}
      role="region"
      aria-label="Threads workspace"
      className={`threads-workspace-drawer threads-density-${preset}`}
      data-density={density}
      data-layout-name={layoutName}
      style={text ? undefined : DRAWER_STYLE}
    >
      <header className="threads-head" style={text ? undefined : HEADER_ROW_STYLE}>
        <div>
          <h2 style={{ margin: 0, fontSize: "15px" }}>Threads</h2>
        </div>
        {onDensityChange && (
          <ThreadDensityToggle
            density={density}
            onChange={onDensityChange}
            customLayout={customLayout}
            onCustomLayoutChange={onCustomLayoutChange}
          />
        )}
        <button
          type="button"
          className="btn primary threads-new-btn"
          data-action="new-thread"
          onClick={onCreateThread}
          title="New thread"
          style={text ? undefined : NEW_THREAD_BUTTON_STYLE}
        >
          + New Thread
        </button>
      </header>

      <div role="group" aria-label="Filter threads" className="threads-filters" style={text ? undefined : FILTER_BAR_STYLE}>
        {FILTERS.map((item) => {
          const pressed = filter === item.id;
          return (
            <button
              key={item.id}
              type="button"
              aria-pressed={pressed}
              data-filter={item.id}
              className="threads-filter"
              onClick={() => onFilterChange?.(item.id)}
              style={text ? undefined : filterPillStyle(pressed)}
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
            placeholder="Filter by computer, title, provider, model, or category…"
            className="threads-search"
            value={searchQuery}
            onChange={(event) => onSearchChange(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape" && searchQuery) {
                event.preventDefault();
                onSearchChange("");
              }
            }}
            style={text ? undefined : SEARCH_INPUT_STYLE}
          />
        </div>
      )}

      {filter !== "archived" && <PeerThreads filter={filter} search={searchQuery} />}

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
              {`Target: ${selectedThread.title} `}<HostBadge name={selectedThread.hostName} />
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
