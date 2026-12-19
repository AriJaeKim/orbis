import type { CSSProperties } from "react";
import type { ThreadRunState } from "./threadsWorkspaceModel";

export const DEFAULT_THREADS_DRAWER_ID = "threads-workspace-drawer";

export const STATUS_COLOR: Record<ThreadRunState, string> = {
  starting: "var(--accent, #38d39f)",
  working: "var(--accent, #38d39f)",
  waiting: "var(--warn, #f5b84b)",
  completed: "var(--info, #5aa9ff)",
  failed: "var(--bad, #f2686b)",
  cancelled: "var(--muted, #8b97ad)",
  idle: "var(--muted, #8b97ad)",
};

export const TOGGLE_BUTTON_STYLE: CSSProperties = {
  display: "inline-flex",
  alignItems: "center",
  gap: "8px",
  padding: "7px 12px",
  borderRadius: "8px",
  border: "1px solid var(--line, currentColor)",
  outlineOffset: "2px",
  background: "var(--panel-2, transparent)",
  color: "var(--text, inherit)",
  cursor: "pointer",
  fontWeight: 600,
};

export const BADGE_PILL_STYLE: CSSProperties = {
  display: "inline-flex",
  alignItems: "center",
  gap: "4px",
  padding: "1px 8px",
  borderRadius: "999px",
  border: "1px solid currentColor",
  fontSize: "12px",
  fontWeight: 600,
  fontVariantNumeric: "tabular-nums",
};

export const HEADER_ROW_STYLE: CSSProperties = {
  display: "flex",
  alignItems: "center",
  justifyContent: "space-between",
  gap: "8px",
  flexWrap: "wrap",
};
