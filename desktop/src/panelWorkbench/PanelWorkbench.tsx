import {
  Component, Suspense, useCallback, useContext, useLayoutEffect, useMemo, useState, type ReactNode, type SyntheticEvent,
} from "react";
import { createPortal } from "react-dom";
import { WorkbenchChatContext } from "../components/live-chat/WorkbenchChatContext";
import type { DataSourceKind } from "../daemonApi";
import { retryFailedPanels } from "../lazyPanels";
import {
  findWorkbenchPanel, WorkbenchPanelHost, WORKBENCH_CONSOLIDATED, WORKBENCH_GROUPS, WORKBENCH_PANELS,
  type WorkbenchPanelDef,
} from "./panelRegistry";
import { useLocalEstop } from "../components/settings-shell/LocalEstop";
import "./panelWorkbench.css";

export interface PanelNavRequest {
  id?: string;
  seq: number;
}

export interface PanelWorkbenchProps {
  /// Where the dashboard data came from; `null` while the first load is in flight or after it failed.
  sourceKind: DataSourceKind | null;
  /// Whether the connection is currently live and fresh (`connStatus.live`). A retained live source after a failed
  /// refresh has `sourceKind === "live"` but `live === false`, and must never read as connected.
  live?: boolean;
  /// Keep pending chat work attached to the shell while other tabs are active.
  visible?: boolean;
  initialPanelId?: string;
  /// External navigation request; incrementing `seq` switches panels without remounting the workbench.
  requestedPanel?: PanelNavRequest;
  /// Reports whether the Workbench Chat composer panel is currently visible.
  onChatVisibleChange?: (visible: boolean) => void;
}

/// Fixed, user-facing text per connection state. Never a token, path or raw error.
export function workbenchConnectionText(sourceKind: DataSourceKind | null, live = true): string {
  if (sourceKind === "live" && !live) return "The daemon connection is not live; showing the last data received. No host action can be confirmed until it reconnects.";
  if (sourceKind === "live") return "Daemon connected. Device preferences stay on this computer.";
  if (sourceKind === "snapshot") return "Showing a saved snapshot. The daemon is not reachable, so no host action can be confirmed.";
  if (sourceKind === "demo") return "Demo mode. No daemon is connected, so no host action can be confirmed.";
  return "Connecting to the daemon. Panels work as local drafts until a host confirms changes.";
}

interface BoundaryState { failed: boolean }

/// A panel that throws while rendering must not take down the shell. Remounted per panel via `key`.
class PanelBoundary extends Component<{ label: string; active?: boolean; children: ReactNode }, BoundaryState> {
  state: BoundaryState = { failed: false };
  static getDerivedStateFromError(): BoundaryState { return { failed: true }; }
  private retry = () => {
    retryFailedPanels();
    this.setState({ failed: false });
  };
  componentWillUnmount() {
    // Ordinary panels get a new boundary on return, so clear their rejected imports before leaving.
    if (this.state.failed) retryFailedPanels();
  }
  componentDidUpdate(previous: Readonly<{ active?: boolean }>) {
    // A retained panel doesn't remount on reselect. Retry only a failed view.
    if (this.state.failed && previous.active === false && this.props.active) this.retry();
  }
  render() {
    if (this.state.failed) {
      return (
        <p className="banner" role="alert" data-testid="workbench-panel-error">
          {this.props.label} could not be displayed.{" "}
          <button type="button" className="btn" onClick={this.retry}>Retry</button>
        </p>
      );
    }
    return this.props.children;
  }
}

function PanelContent({ panel }: { panel: WorkbenchPanelDef }) {
  return (
    <Suspense fallback={<p className="muted" role="status">Loading {panel.label}…</p>}>
      <WorkbenchPanelHost panel={panel} />
    </Suspense>
  );
}

const chatPanel = findWorkbenchPanel("live-chat");

function ignoreDetachedEvent(event: SyntheticEvent) {
  if (event.currentTarget.isConnected) return;
  event.preventDefault();
  event.stopPropagation();
}

function RetainedChat({ connected, panel }: { connected: boolean; panel: WorkbenchPanelDef }) {
  const { thread, live } = useContext(WorkbenchChatContext);
  const writable = connected && live;
  // Navigation alone should not rerender the chat. Connection changes still
  // reach its queue immediately, even if a receipt arrives while detached.
  return useMemo(() => (
    <WorkbenchChatContext.Provider value={{ thread, live: writable }}>
      <div onKeyDownCapture={ignoreDetachedEvent} onClickCapture={ignoreDetachedEvent}>
        <PanelContent panel={panel} />
      </div>
    </WorkbenchChatContext.Provider>
  ), [panel, thread, writable]);
}

export function PanelWorkbench({
  sourceKind, live = true, visible = true, initialPanelId, requestedPanel, onChatVisibleChange,
}: PanelWorkbenchProps) {
  const [selectedId, setSelectedId] = useState<string>(() => {
    const candidate = requestedPanel && requestedPanel.seq > 0 ? requestedPanel.id : initialPanelId;
    return candidate && findWorkbenchPanel(candidate) ? candidate : WORKBENCH_PANELS[0].id;
  });
  const [appliedPanelSeq, setAppliedPanelSeq] = useState<number>(requestedPanel?.seq ?? 0);
  if (requestedPanel && requestedPanel.seq > 0 && requestedPanel.seq !== appliedPanelSeq) {
    setAppliedPanelSeq(requestedPanel.seq);
    if (requestedPanel.id && findWorkbenchPanel(requestedPanel.id)) {
      setSelectedId(requestedPanel.id);
    }
  }
  const selected = findWorkbenchPanel(selectedId) ?? WORKBENCH_PANELS[0];
  const chatVisible = Boolean(visible && chatPanel && selected.id === chatPanel.id);
  useLayoutEffect(() => {
    onChatVisibleChange?.(chatVisible);
    return () => {
      if (chatVisible) onChatVisibleChange?.(false);
    };
  }, [chatVisible, onChatVisibleChange]);
  // Create the portal target only when the chat slot first enters the document.
  // Reattach the same target on return, preserving React state and pending receipts.
  const [chatTarget, setChatTarget] = useState<HTMLDivElement | null>(null);
  const mountChat = useCallback((slot: HTMLDivElement | null) => {
    if (!slot) chatTarget?.remove();
    else if (chatTarget) slot.appendChild(chatTarget);
    else setChatTarget(slot.appendChild(document.createElement("div")));
  }, [chatTarget]);
  const [query, setQuery] = useState("");
  const [category, setCategory] = useState("");
  const terms = query.trim().toLowerCase().split(/\s+/);
  const matches = WORKBENCH_PANELS.filter(panel => {
    if (category && category !== panel.group) return false;
    const group = WORKBENCH_GROUPS.find(g => g.id === panel.group);
    const text = [group?.label, panel.label, panel.summary, panel.notice, panel.id].join(" ").toLowerCase();
    return terms.every(term => text.includes(term));
  });
  const estop = useLocalEstop(sourceKind === "live" && live, visible);
  const stopRequest = requestedPanel?.id === "estop" ? requestedPanel.seq : undefined;
  const focusStop = useCallback((header: HTMLElement | null) => {
    if (stopRequest) header?.focus();
  }, [stopRequest]);
  const workbench = visible && (
    <div className="workbench" data-testid="panel-workbench">
      <header className="workbench-head" tabIndex={-1} ref={focusStop}>
        <h1>Settings</h1>
        {estop}
        <p className="muted small" role="status" data-testid="workbench-connection" data-source={sourceKind === "live" && !live ? "stale" : sourceKind ?? "pending"}>
          {workbenchConnectionText(sourceKind, live)}
        </p>
      </header>
      <div className="workbench-body">
        <nav className="workbench-nav" aria-label="Panel directory">
          <input type="search" aria-label="Search settings" placeholder="Search settings" value={query}
            onChange={event => setQuery(event.target.value)}
            onKeyDown={event => {
              if (event.key === "Escape" && query) {
                event.stopPropagation();
                setQuery("");
              }
            }} />
          <select aria-label="Settings category" value={category} onChange={event => setCategory(event.target.value)}>
            <option value="">All categories</option>
            {WORKBENCH_GROUPS.map(group => <option key={group.id} value={group.id}>{group.label}</option>)}
          </select>
          {!matches.length && <p role="status">No matching settings.</p>}
          {WORKBENCH_GROUPS.filter(group => matches.some(panel => panel.group === group.id)).map((group) => (
            <section key={group.id} aria-label={group.label}>
              <h2 className="workbench-group">{group.label}</h2>
              <ul>
                {matches.filter((panel) => panel.group === group.id).map((panel) => (
                  <li key={panel.id}>
                    <button
                      type="button"
                      className={`workbench-item${panel.id === selected.id ? " active" : ""}`}
                      aria-current={panel.id === selected.id ? "page" : undefined}
                      data-panel-id={panel.id}
                      onClick={() => setSelectedId(panel.id)}
                      onMouseEnter={panel.preload}
                      onFocus={panel.preload}
                    >
                      {panel.label}
                    </button>
                  </li>
                ))}
              </ul>
            </section>
          ))}
          <p hidden={Boolean(query || category)} className="muted small workbench-consolidated">
            {WORKBENCH_CONSOLIDATED.map((c) => `${c.component} is shown inside ${findWorkbenchPanel(c.reachableVia)?.label ?? c.reachableVia}.`).join(" ")}
          </p>
        </nav>
        <section className="workbench-stage" aria-label={selected.label} data-testid="workbench-stage" data-panel-id={selected.id}>
          <p className="muted small">{selected.summary}</p>
          {selected.notice && <p className="banner" role="note" data-testid="workbench-notice">{selected.notice}</p>}
          {selected === chatPanel ? <div ref={mountChat} /> : (
            <PanelBoundary key={selected.id} label={selected.label}>
              <PanelContent panel={selected} />
            </PanelBoundary>
          )}
        </section>
      </div>
    </div>
  );
  return <>
    {workbench}
    {chatTarget && chatPanel && createPortal(
      <PanelBoundary label={chatPanel.label} active={visible && selected === chatPanel}>
        <RetainedChat panel={chatPanel} connected={sourceKind === "live" && live} />
      </PanelBoundary>,
      chatTarget,
    )}
  </>;
}
