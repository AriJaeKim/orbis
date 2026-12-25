import { useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";
import { HostBadge } from "../HostBadge";
import { formatCompactThreadLabel } from "../threadLabel";
import { FLEET_ORCHESTRATOR_ID } from "./subagentTreeAdapter";
import "./subagentInspectorDrawer.css";
import { startVisibleInterval } from "../useIdlePreload";

export type SubagentStatus = "working" | "completed" | "failed" | "waiting";

export interface SubagentDiffStat {
  files: number;
  insertions: number;
  deletions: number;
}

export interface SubagentNode {
  id: string;
  name: string;
  role?: string;
  status: SubagentStatus;
  model: string;
  provider?: string;
  hostName?: string;
  effort?: string;
  canStop?: boolean;
  elapsedMs?: number;
  startedAtMs?: number;
  brief?: string;
  diffStat?: string | SubagentDiffStat;
  logs?: string | readonly string[];
  summary?: string;
  children?: readonly SubagentNode[];
}

export interface SubagentInspectorDrawerProps {
  open: boolean;
  root: SubagentNode | null;
  selectedId?: string | null;
  onSelectNode?: (nodeId: string, node: SubagentNode) => void;
  onClose: () => void;
  onBack?: () => void;
  onStop?: (nodeId: string) => Promise<void> | void;
  /** Extra detail for the selected agent, such as its messages. */
  renderDetail?: (nodeId: string) => ReactNode;
  disableEscape?: boolean;
  maxDepth?: number;
  title?: string;
  className?: string;
}

const DEFAULT_MAX_DEPTH = 6;
const MS_PER_SECOND = 1000;
const SECONDS_PER_MINUTE = 60;
const MINUTES_PER_HOUR = 60;
const TREE_INDENT_BASE_PX = 8;
const TREE_INDENT_STEP_PX = 12;
const STATUS_LABELS = { working: "Working", completed: "Completed", failed: "Failed", waiting: "Waiting" } as const;
const PROVIDERS = [
  { match: /codex|openai/i, badge: "CO", label: "Codex" },
  { match: /claude|anthropic/i, badge: "CL", label: "Claude" },
  { match: /antigravity|gemini|google/i, badge: "AG", label: "Antigravity" },
  { match: /local|ollama|bonsai/i, badge: "LO", label: "Local" },
] as const;

function agentMetadata(node: SubagentNode) {
  const provider = PROVIDERS.find(({ match }) => match.test(node.provider || node.model));
  const model = node.model
    .replace(/^gpt-(\d+)\.(\d+)-([a-z]+)$/i, (_, major, minor, name: string) => `${major}.${minor} ${titleCase(name)}`)
    .replace(/^claude-([a-z]+)-(\d+)-(\d+)$/i, (_, name: string, major, minor) => `${titleCase(name)} ${major}.${minor}`);
  return {
    badge: provider?.badge ?? "—",
    label: [provider?.label ?? (node.provider || "Unknown provider"), model || "Unknown model",
      node.effort ? titleCase(node.effort) : "Unknown effort"].join(" · "),
  };
}

function titleCase(value: string): string {
  return value.charAt(0).toUpperCase() + value.slice(1);
}

function elapsedFor(node: SubagentNode, nowMs: number): number | undefined {
  if (node.elapsedMs !== undefined) return node.elapsedMs;
  if (node.status === "working" && node.startedAtMs !== undefined) {
    return Math.max(0, nowMs - node.startedAtMs);
  }
}

function listNodes(
  node: SubagentNode,
  maxDepth: number,
  depth = 0,
  visited = new Set<string>(),
): SubagentNode[] {
  if (depth > maxDepth || visited.has(node.id)) return [];
  visited.add(node.id);
  return [node, ...(node.children ?? []).flatMap((child) => listNodes(child, maxDepth, depth + 1, visited))];
}

export function formatElapsedMs(elapsedMs?: number): string {
  if (elapsedMs === undefined || !Number.isFinite(elapsedMs) || elapsedMs < 0) {
    return "—";
  }
  const totalSeconds = Math.floor(elapsedMs / MS_PER_SECOND);
  if (totalSeconds < SECONDS_PER_MINUTE) return `${totalSeconds}s`;
  const minutes = Math.floor(totalSeconds / SECONDS_PER_MINUTE);
  const seconds = totalSeconds % SECONDS_PER_MINUTE;
  if (minutes < MINUTES_PER_HOUR) return `${minutes}m ${seconds}s`;
  const hours = Math.floor(minutes / MINUTES_PER_HOUR);
  const remMinutes = minutes % MINUTES_PER_HOUR;
  return `${hours}h ${String(remMinutes).padStart(2, "0")}m`;
}

export function formatDiffStat(diffStat?: string | SubagentDiffStat): string | null {
  if (!diffStat) return null;
  if (typeof diffStat === "string") return diffStat;
  return `${diffStat.files} files, +${diffStat.insertions} / -${diffStat.deletions}`;
}

export function redactLogStream(logs?: string | readonly string[]): string {
  if (!logs) return "";
  const raw = typeof logs === "string" ? logs : logs.join("\n");
  if (!raw) return "";
  return raw
    .replace(/-----BEGIN(?:\s+[A-Z0-9]+)*\s+PRIVATE\s+KEY-----/gi, "[REDACTED]")
    .replace(/\b(Bearer\s+)[A-Za-z0-9._~+/=-]+/gi, "$1[REDACTED]")
    .replace(/(Authorization\s*[:=]\s*["']?Basic\s+)[A-Za-z0-9+/=-]+/gi, "$1[REDACTED]")
    .replace(
      /\b(Basic\s+)(?=[A-Za-z0-9+/]*(?:[a-z][A-Z]|[A-Z]{2,}[a-z]|[0-9+/=]))[A-Za-z0-9+/]{4,}={0,2}\b/g,
      "$1[REDACTED]",
    )
    .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)([^\s/@:]+:[^\s/@]+@)/g, "$1[REDACTED]@")
    .replace(
      /(\b[A-Za-z0-9_-]*(?:api[_-]?key|token|secret|password)["']?\s*[:=]\s*)(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s&;,)"'}\]]+)/gi,
      "$1[REDACTED]",
    )
    .replace(/\beyJ[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]{4,}\.[A-Za-z0-9_-]{4,}\b/g, "[REDACTED]")
    .replace(
      /\b(sk-[A-Za-z0-9_-]{8,}|gh[pours]_[A-Za-z0-9]{8,}|github_pat_[A-Za-z0-9_]{8,}|xox[baprs]-[A-Za-z0-9-]{8,}|AIza[0-9A-Za-z_-]{16,}|(?:AKIA|ASIA)[0-9A-Z]{12,}|dp\.[a-z0-9_-]+\.[A-Za-z0-9._-]{8,})\b/g,
      "[REDACTED]",
    );
}

function findNodeById(
  node: SubagentNode | null,
  targetId: string | null | undefined,
  maxDepth: number,
  depth = 0,
  visited = new Set<string>(),
): SubagentNode | null {
  if (!node || !targetId || depth > maxDepth || visited.has(node.id)) return null;
  if (node.id === targetId) return node;
  visited.add(node.id);
  for (const child of node.children ?? []) {
    const match = findNodeById(child, targetId, maxDepth, depth + 1, visited);
    if (match) return match;
  }
  return null;
}

function hasWorkingDescendant(
  node: SubagentNode | null,
  maxDepth: number,
  depth = 0,
  visited = new Set<string>(),
): boolean {
  if (!node || depth > maxDepth || visited.has(node.id)) return false;
  if (node.status === "working" && node.startedAtMs !== undefined && node.elapsedMs === undefined) {
    return true;
  }
  visited.add(node.id);
  return (node.children ?? []).some((child) =>
    hasWorkingDescendant(child, maxDepth, depth + 1, visited),
  );
}

interface TreeBranchProps {
  node: SubagentNode;
  depth: number;
  maxDepth: number;
  selectedId: string | null;
  nowMs: number;
  visited: ReadonlySet<string>;
  onSelect: (node: SubagentNode) => void;
}

function TreeBranch({
  node,
  depth,
  maxDepth,
  selectedId,
  nowMs,
  visited,
  onSelect,
}: TreeBranchProps) {
  if (visited.has(node.id)) return null;
  const nextVisited = new Set(visited);
  nextVisited.add(node.id);

  const isSelected = node.id === selectedId;
  const elapsedMs = elapsedFor(node, nowMs);
  const children = node.children ?? [];
  const atDepthLimit = depth >= maxDepth;

  return (
    <>
      <button
        type="button"
        role="treeitem"
        aria-level={depth + 1}
        aria-selected={isSelected}
        className="fw-hairline-row fw-subagent-tree-row"
        style={{ paddingLeft: `${TREE_INDENT_BASE_PX + depth * TREE_INDENT_STEP_PX}px` }}
        onClick={() => onSelect(node)}
      >
        <span className="fw-subagent-tree-row-main">
          <span
            className={`fw-subagent-status-dot fw-subagent-status-dot--${node.status}`}
            aria-label={`Status: ${node.status}`}
          />
          <span
            className="fw-subagent-tree-name"
            title={node.name}
          >
            {formatCompactThreadLabel(node.name, { isSubagent: depth > 0 })}
          </span>
          {node.role ? <span className="fw-mono-meta">{node.role}</span> : null}
        </span>
        <span className="fw-subagent-tree-meta">
          <span className="fw-mono-meta">{node.model}</span>
          <HostBadge name={node.hostName} />
          <span className="fw-mono-meta fw-tabular">{formatElapsedMs(elapsedMs)}</span>
        </span>
      </button>
      {children.length > 0 && !atDepthLimit
        ? children.map((child) => (
            <TreeBranch
              key={child.id}
              node={child}
              depth={depth + 1}
              maxDepth={maxDepth}
              selectedId={selectedId}
              nowMs={nowMs}
              visited={nextVisited}
              onSelect={onSelect}
            />
          ))
        : null}
      {children.length > 0 && atDepthLimit ? (
        <div
          className="fw-mono-meta fw-subagent-depth-note"
          style={{ paddingLeft: `${TREE_INDENT_BASE_PX + (depth + 1) * TREE_INDENT_STEP_PX}px` }}
        >
          +{children.length} nested (depth limit {maxDepth})
        </div>
      ) : null}
    </>
  );
}

export function SubagentInspectorDrawer({
  open,
  root,
  selectedId,
  onSelectNode,
  onClose,
  onBack,
  onStop,
  renderDetail,
  disableEscape = false,
  maxDepth = DEFAULT_MAX_DEPTH,
  title = "Agents",
  className = "",
}: SubagentInspectorDrawerProps) {
  const safeMaxDepth = Math.max(0, Math.floor(maxDepth));
  const isControlled = selectedId !== undefined;
  const [internalSelectedId, setInternalSelectedId] = useState<string | null>(null);
  const [pendingStops, setPendingStops] = useState<ReadonlySet<string>>(new Set());
  const [stopError, setStopError] = useState("");
  const stopInFlight = useRef(new Set<string>());
  const rowDescriptionPrefix = useId();
  const [nowMs, setNowMs] = useState<number>(() => Date.now());
  const drawerRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    if (!open || disableEscape) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      if (drawerRef.current?.closest('[aria-hidden="true"]')) return;
      event.preventDefault();
      onClose();
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open, disableEscape, onClose]);

  const shouldTick = useMemo(
    () => open && hasWorkingDescendant(root, safeMaxDepth),
    [open, root, safeMaxDepth],
  );

  useEffect(() => {
    if (!shouldTick) return;
    setNowMs(Date.now());
    return startVisibleInterval(() => setNowMs(Date.now()), MS_PER_SECOND);
  }, [shouldTick]);

  const activeId = isControlled ? selectedId : internalSelectedId;
  const selectedNode = useMemo(() => {
    return findNodeById(root, activeId, safeMaxDepth);
  }, [root, activeId, safeMaxDepth]);

  if (!open) return null;

  const handleSelect = (node: SubagentNode) => {
    if (!isControlled) {
      setInternalSelectedId(node.id);
    }
    onSelectNode?.(node.id, node);
  };

  const selectedElapsedMs = selectedNode ? elapsedFor(selectedNode, nowMs) : undefined;
  const formattedDiff = selectedNode ? formatDiffStat(selectedNode.diffStat) : null;
  const redactedBrief = selectedNode?.brief ? redactLogStream(selectedNode.brief) : "";
  const redactedSummary = selectedNode?.summary ? redactLogStream(selectedNode.summary) : "";
  const redactedLogs = selectedNode ? redactLogStream(selectedNode.logs) : "";
  const rows = !selectedNode && root
    ? listNodes(root, safeMaxDepth).filter((node) => node.id !== FLEET_ORCHESTRATOR_ID)
      .sort((a, b) => Number(b.status === "working") - Number(a.status === "working"))
    : [];

  const handleStop = async (node: SubagentNode) => {
    if (!onStop || stopInFlight.current.has(node.id) || !window.confirm(`Stop ${node.name}?`)) return;
    stopInFlight.current.add(node.id);
    setPendingStops(new Set(stopInFlight.current));
    setStopError("");
    try {
      await onStop(node.id);
    } catch {
      setStopError("Could not stop the agent. Try again.");
    } finally {
      stopInFlight.current.delete(node.id);
      setPendingStops(new Set(stopInFlight.current));
    }
  };

  return (
    <aside
      ref={drawerRef}
      className={`fw-subagent-drawer ${className}`.trim()}
      aria-label={title}
      role="complementary"
    >
      <div className="fw-subagent-sheet-handle" aria-hidden="true" />
      <header className="fw-subagent-drawer-header">
          <button
            type="button"
            className="fw-subagent-close-btn"
            aria-label="Close inspector"
            onClick={onClose}
          >
            <svg width="14" height="14" viewBox="0 0 14 14" fill="none" aria-hidden="true">
              <path
                d="M3.5 3.5L10.5 10.5M10.5 3.5L3.5 10.5"
                stroke="currentColor"
                strokeWidth="1.5"
                strokeLinecap="round"
              />
            </svg>
          </button>
        <h2 className="fw-subagent-drawer-title">{title}</h2>
        {selectedNode ? (
          <button type="button" className="fw-subagent-back" onClick={() => {
            if (!isControlled) setInternalSelectedId(null);
            onBack?.();
          }}>All agents</button>
        ) : null}
      </header>

      {root && selectedNode ? (
        <div className="fw-subagent-drawer-body">
          <section className="fw-subagent-tree-section" aria-label="Subagent execution tree">
            <h3 className="fw-subagent-section-label">Execution Tree</h3>
            <div className="fw-subagent-tree" role="tree" aria-label="Subagent tree">
              <TreeBranch
                node={root}
                depth={0}
                maxDepth={safeMaxDepth}
                selectedId={selectedNode?.id ?? null}
                nowMs={nowMs}
                visited={new Set<string>()}
                onSelect={handleSelect}
              />
            </div>
          </section>

          {selectedNode ? (
            <section className="fw-subagent-detail" aria-label="Selected subagent details">
              <div className="fw-subagent-detail-header">
                <div className="fw-subagent-detail-title-row">
                  <span
                    className={`fw-subagent-status-dot fw-subagent-status-dot--${selectedNode.status}`}
                    aria-hidden="true"
                  />
                  <h3 className="fw-subagent-detail-name">{selectedNode.name}</h3>
                </div>
                <div className="fw-subagent-detail-meta-row">
                  <span className="fw-mono-meta">{selectedNode.status}</span>
                  <span className="fw-mono-meta">{agentMetadata(selectedNode).label}</span>
                  <HostBadge name={selectedNode.hostName} />
                  <span className="fw-mono-meta fw-tabular">
                    {formatElapsedMs(selectedElapsedMs)}
                  </span>
                  {formattedDiff ? <span className="fw-mono-meta fw-tabular">{formattedDiff}</span> : null}
                </div>
              </div>

              {redactedBrief ? (
                <div className="fw-subagent-block">
                  <h4 className="fw-subagent-section-label">Brief</h4>
                  <p className="fw-subagent-prose">{redactedBrief}</p>
                </div>
              ) : null}

              {redactedSummary ? (
                <div className="fw-subagent-block">
                  <h4 className="fw-subagent-section-label">Summary</h4>
                  <p className="fw-subagent-prose">{redactedSummary}</p>
                </div>
              ) : null}

              {renderDetail?.(selectedNode.id)}

              <div className="fw-subagent-block">
                <h4 className="fw-subagent-section-label">Redacted Log Stream</h4>
                <pre className="fw-subagent-logs" aria-label="Redacted log stream">
                  {redactedLogs || "No log output"}
                </pre>
              </div>
            </section>
          ) : null}
        </div>
      ) : rows.length > 0 ? (
        <div className="fw-subagent-drawer-body">
          {stopError ? <p className="fw-subagent-stop-error" role="alert">{stopError}</p> : null}
          <ul className="fw-agent-list" aria-label="Agent runs">
            {rows.map((node) => {
              const metadata = agentMetadata(node);
              const terminal = node.status === "completed" || node.status === "failed";
              const preview = terminal ? redactLogStream(node.summary) : "";
              const descriptionId = `${rowDescriptionPrefix}-${encodeURIComponent(node.id)}`;
              return (
                <li key={node.id} className={`fw-agent-row fw-agent-row--${node.status}`}>
                  <button type="button" className="fw-agent-open" aria-label={`Inspect ${node.name}`}
                    aria-describedby={`${descriptionId}-status ${descriptionId}-meta${preview ? ` ${descriptionId}-summary` : ""}`}
                    onClick={() => handleSelect(node)}>
                    <span className="fw-agent-head">
                      <span className={`fw-subagent-status-dot fw-subagent-status-dot--${node.status}`} aria-hidden="true" />
                      <strong className="fw-agent-title" title={node.name}>{node.name}</strong>
                      <span className="fw-agent-status" id={`${descriptionId}-status`}>· {STATUS_LABELS[node.status]}</span>
                      <span className="fw-agent-time">{formatElapsedMs(elapsedFor(node, nowMs))}</span>
                      <span className="fw-agent-chevron" aria-hidden="true">›</span>
                    </span>
                    <span className="fw-agent-meta">
                      <span className="fw-agent-provider" aria-hidden="true">{metadata.badge}</span>
                      <span className="fw-agent-metadata" id={`${descriptionId}-meta`} title={metadata.label}>{metadata.label}</span>
                      <HostBadge name={node.hostName} />
                    </span>
                    {preview ? <span className="fw-agent-summary" id={`${descriptionId}-summary`}>{preview}</span> : null}
                  </button>
                  {node.status === "working" && node.canStop && onStop ? (
                    <button type="button" className="fw-agent-stop" aria-label={`Stop ${node.name}`}
                      disabled={pendingStops.has(node.id)} onClick={() => void handleStop(node)}>
                      <svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true">
                        <rect x="3" y="3" width="8" height="8" rx="1" fill="currentColor" />
                      </svg>
                    </button>
                  ) : null}
                </li>
              );
            })}
          </ul>
        </div>
      ) : (
        <div className="fw-subagent-detail">
          <p className="fw-subagent-prose">No agent runs yet.</p>
        </div>
      )}
    </aside>
  );
}
