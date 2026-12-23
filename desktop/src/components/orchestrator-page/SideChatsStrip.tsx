import "./sideChatsStrip.css";
import type { ThreadRunState } from "../../threadsWorkspaceModel";
import { HostBadge } from "../../HostBadge";
import { redactLogStream } from "../SubagentInspectorDrawer";

export const SIDE_CHAT_MAX_LABEL_CHARS = 18;
export const SIDE_CHAT_HEX_ID_CHARS = 4;
export const SIDE_CHAT_FALLBACK_PREFIX = "Sub · ";
const SIDE_CHAT_ELLIPSIS = "…";

export type SideChatStatus = "working" | "waiting" | "completed" | "failed" | "idle";
export type SideChatKind = "thread" | "subagent";

export interface SideChatItem {
  id: string;
  title?: string | null;
  subtitle?: string | null;
  kind: SideChatKind;
  status: SideChatStatus;
  model?: string | null;
  hostName?: string | null;
  unreadCount?: number;
}

export interface SideChatsStripProps {
  items: readonly SideChatItem[];
  activeId?: string | null;
  onSelect: (id: string, item: SideChatItem) => void;
  onInspectSubagents?: () => void;
  className?: string;
}

export function mapThreadRunStateToSideChatStatus(state: ThreadRunState): SideChatStatus {
  switch (state) {
    case "starting":
    case "working":
      return "working";
    case "waiting":
      return "waiting";
    case "completed":
      return "completed";
    case "failed":
    case "cancelled":
      return "failed";
    case "idle":
    default:
      return "idle";
  }
}

export function extractShortIdHex(id: string): string {
  const trimmed = id.trim();
  const segments = trimmed.split(/[-_:]+/).filter(Boolean);
  const tail = segments.length > 0 ? segments[segments.length - 1] : trimmed;
  const hexTail = tail.replace(/[^0-9a-fA-F]/g, "");
  if (hexTail.length >= SIDE_CHAT_HEX_ID_CHARS) {
    return hexTail.slice(0, SIDE_CHAT_HEX_ID_CHARS).toLowerCase();
  }
  const hexAll = trimmed.replace(/[^0-9a-fA-F]/g, "");
  if (hexAll.length >= SIDE_CHAT_HEX_ID_CHARS) {
    return hexAll.slice(-SIDE_CHAT_HEX_ID_CHARS).toLowerCase();
  }
  const alnum = tail.replace(/[^0-9a-zA-Z]/g, "");
  if (alnum.length > 0) {
    return alnum.slice(0, SIDE_CHAT_HEX_ID_CHARS).toLowerCase();
  }
  return "0".repeat(SIDE_CHAT_HEX_ID_CHARS);
}

export function formatSideChatLabel(item: Pick<SideChatItem, "id" | "title">): string {
  const rawTitle = typeof item.title === "string" ? item.title.trim() : "";
  if (!rawTitle || rawTitle === item.id.trim()) {
    return `${SIDE_CHAT_FALLBACK_PREFIX}${extractShortIdHex(item.id)}`;
  }
  const safeTitle = redactLogStream(rawTitle);
  if (safeTitle.length <= SIDE_CHAT_MAX_LABEL_CHARS) {
    return safeTitle;
  }
  const maxBodyChars = SIDE_CHAT_MAX_LABEL_CHARS - SIDE_CHAT_ELLIPSIS.length;
  return `${safeTitle.slice(0, maxBodyChars).trimEnd()}${SIDE_CHAT_ELLIPSIS}`;
}

export function formatSideChatTooltip(item: SideChatItem): string {
  const rawTitle = typeof item.title === "string" ? item.title.trim() : "";
  const rawSubtitle = typeof item.subtitle === "string" ? item.subtitle.trim() : "";
  const heading = rawTitle && rawTitle !== item.id.trim()
    ? redactLogStream(rawTitle)
    : `${SIDE_CHAT_FALLBACK_PREFIX}${extractShortIdHex(item.id)} (${item.id})`;
  const metaParts: string[] = [item.status];
  if (item.model && item.model.trim().length > 0) {
    metaParts.push(item.model.trim());
  }
  if (item.hostName) metaParts.push(`on ${item.hostName}`);
  const detail = rawSubtitle ? ` — ${redactLogStream(rawSubtitle)}` : "";
  return `${heading}${detail} — ${metaParts.join(" · ")}`;
}

export function SideChatsStrip({
  items,
  activeId = null,
  onSelect,
  onInspectSubagents,
  className = "",
}: SideChatsStripProps) {
  if (items.length === 0) return null;

  return (
    <div
      className={`orch-sidechats-strip ${className}`.trim()}
      role="navigation"
      aria-label="Side chats and subagents"
      data-testid="side-chats-strip"
    >
      <div className="orch-sidechats-list">
        {items.map((item) => {
          const isActive = item.id === activeId;
          const label = formatSideChatLabel(item);
          const tooltip = formatSideChatTooltip(item);
          return (
            <button
              key={item.id}
              type="button"
              className={`orch-sidechat-chip orch-sidechat-chip--${item.kind}`}
              aria-current={isActive ? "true" : undefined}
              aria-pressed={isActive}
              title={tooltip}
              data-sidechat-id={item.id}
              data-sidechat-kind={item.kind}
              onClick={() => onSelect(item.id, item)}
            >
              <span
                className={`orch-sidechat-dot orch-sidechat-dot--${item.status}`}
                aria-hidden="true"
              />
              <span className="orch-sidechat-label">{label}</span>
              <HostBadge name={item.hostName} className="orch-sidechat-host" />
              {typeof item.unreadCount === "number" && item.unreadCount > 0 ? (
                <span className="orch-sidechat-unread" aria-label={`${item.unreadCount} unread`}>
                  {item.unreadCount}
                </span>
              ) : null}
            </button>
          );
        })}
      </div>
      {onInspectSubagents ? (
        <button
          type="button"
          className="orch-sidechats-inspect-btn"
          onClick={onInspectSubagents}
          title="Open Subagent Inspector"
          aria-label="Inspect subagents"
        >
          Inspect
        </button>
      ) : null}
    </div>
  );
}
