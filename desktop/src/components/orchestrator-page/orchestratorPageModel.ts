/** Pure model for the full-screen Orchestrator page. No DOM, no network. */
import type { TranscriptMedia, TranscriptStep } from "../../threadTranscript";
import type { RagTraceData } from "../rag-trace";
import {
  COMPACT_ELLIPSIS,
  COMPACT_LONG_HEX_MIN_LEN,
  COMPACT_MAIN_PREFIX,
  COMPACT_SUB_PREFIX,
  COMPACT_THREAD_ID_SUFFIX_CHARS,
  COMPACT_THREAD_LABEL_MAX_CHARS,
  formatCompactThreadLabel,
  type CompactThreadLabelOptions,
} from "../../threadLabel";

export {
  COMPACT_ELLIPSIS,
  COMPACT_LONG_HEX_MIN_LEN,
  COMPACT_MAIN_PREFIX,
  COMPACT_SUB_PREFIX,
  COMPACT_THREAD_ID_SUFFIX_CHARS,
  COMPACT_THREAD_LABEL_MAX_CHARS,
  formatCompactThreadLabel,
  type CompactThreadLabelOptions,
};

export const ORCHESTRATOR_PAGE_CONFIG = {
  /** Viewport width (px) at or below which the page renders full-screen. */
  mobileBreakpointPx: 720,
  draftStorageKey: "fw.prompter.draft",
  stageCollapsedStorageKey: "fw.prompter.stageCollapsed",
  stageBodyId: "orch-stage-body",
  defaultStageTitle: "Execution Stage",
  copyFeedbackDurationMs: 1500,
  defaultDelegateStreams: 4 as DelegateStreams,
  /** Max stream entries kept in memory/rendered. */
  streamCap: 500,
  /** Distance from the bottom (px) still treated as "at bottom" for autoscroll. */
  bottomThresholdPx: 48,
} as const;

export type OrchestratorStatus = "idle" | "running" | "blocked";
export type StreamEntryKind = "user" | "orchestrator" | "delegate" | "clarify" | "system";
export type DelegateMode = "off" | "smart" | "all";

export interface OrchestratorState {
  status: OrchestratorStatus;
  model: string;
  /** Context usage 0-100; undefined = unknown (never shown as 0). */
  ctxPct?: number;
}

export interface StreamEntry extends TranscriptMedia {
  seq: number;
  replyId?: string;
  streaming?: boolean;
  kind: StreamEntryKind;
  text: string;
  agent?: string;
  model?: string;
  status?: string;
  createdAt?: string;
  partial?: boolean;
  finishReason?: string;
  ragTrace?: RagTraceData;
  activity?: readonly TranscriptStep[];
}

export interface ThreadPillItem {
  id: string;
  title: string;
  active?: boolean;
  isSubagent?: boolean;
  status?: string;
}

export interface ExecutionStageItem {
  id: string;
  label: string;
  status?: string;
  detail?: string;
  isSubagent?: boolean;
}

export interface ExecutionStageCardData {
  title?: string;
  phase?: string;
  items: readonly ExecutionStageItem[];
}

/** Format an optional ISO timestamp into a compact local HH:MM string, or null if invalid/absent. */
export function formatEntryTimestamp(createdAt?: string): string | null {
  if (!createdAt) return null;
  const ms = Date.parse(createdAt);
  if (!Number.isFinite(ms)) return null;
  const d = new Date(ms);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `${hh}:${mm}`;
}

/** "auto" lets the orchestrator choose the stream count. */
export type DelegateStreams = number | "auto" | "unlimited";

export interface DelegateSetting {
  always?: boolean;
  mode: DelegateMode;
  streams: DelegateStreams;
}

export const DELEGATE_STREAM_OPTIONS: readonly DelegateStreams[] = ["auto", 2, 4, 6, 8, "unlimited"] as const;

export interface PromptRequest {
  /** Reconcile this confirmed request only. Never upload, create a thread, or post a prompt. */
  refreshReceipt?: string;
  /** Pin follow-ups to the thread that received the original turn. */
  targetThreadId?: string;
  files?: readonly File[];
  /** Move an attachment draft when the first send creates its destination. */
  onThreadCreated?: (threadId: string) => void;
  /** Stable client_request_id immediately before the recorded prompt is posted. */
  onRequestId?: (id: string) => void;
  /** The host accepted the turn. Only history synchronization remains. */
  onRecorded?: () => void;
  model?: string;
  effort?: string;
  text: string;
  clarify: boolean;
  delegate: DelegateSetting;
}

export type SendPromptHandler = (request: PromptRequest) => Promise<{ accepted: boolean; error?: string }>;

export const DELEGATE_MODES: readonly { value: DelegateMode; label: string }[] = [
  { value: "off", label: "Off" },
  { value: "smart", label: "Smart" },
  { value: "all", label: "All" },
] as const;

export type PageLayout = "fullscreen" | "split";

export function pageLayout(viewportWidthPx: number): PageLayout {
  return viewportWidthPx <= ORCHESTRATOR_PAGE_CONFIG.mobileBreakpointPx ? "fullscreen" : "split";
}

/** Fail closed: writable only when a host handler is wired. */
export function isReadOnly(onSendPrompt: SendPromptHandler | undefined): boolean {
  return typeof onSendPrompt !== "function";
}

export function formatStatusPill(state: OrchestratorState): string {
  const label = state.status === "running" ? "Running" : state.status === "blocked" ? "Blocked" : "Idle";
  const ctx = typeof state.ctxPct === "number" && Number.isFinite(state.ctxPct)
    ? `ctx ${Math.round(Math.min(100, Math.max(0, state.ctxPct)))}%`
    : "ctx n/a";
  return `${label} · ${state.model || "unknown model"} · ${ctx}`;
}

export function formatDelegateLabel(d: DelegateSetting): string {
  const mode = DELEGATE_MODES.find((m) => m.value === d.mode)?.label ?? "Off";
  return d.mode === "off"
    ? "Auto-Delegate: Off"
    : `Auto-Delegate: ${mode} · ${typeof d.streams === "number" ? `${d.streams}x` : formatStreamsOption(d.streams)}`;
}

export function formatClarifyLabel(on: boolean): string {
  return `Clarify: ${on ? "ON" : "OFF"}`;
}

export function capStream(entries: readonly StreamEntry[], cap: number = ORCHESTRATOR_PAGE_CONFIG.streamCap): StreamEntry[] {
  return entries.length > cap ? entries.slice(entries.length - cap) : entries.slice();
}

/** Enter sends, Shift+Enter newline, IME composition never sends. */
export function shouldSendOnKey(e: { key: string; shiftKey?: boolean; isComposing?: boolean }): boolean {
  return e.key === "Enter" && !e.shiftKey && !e.isComposing;
}

export function canSend(text: string, readOnly: boolean, sending: boolean, fileCount = 0): boolean {
  return !readOnly && !sending && (text.trim().length > 0 || fileCount > 0);
}

interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

function defaultStorage(): StorageLike | undefined {
  try {
    return typeof sessionStorage === "undefined" ? undefined : sessionStorage;
  } catch {
    return undefined;
  }
}

export function loadDraft(storage: StorageLike | undefined = defaultStorage()): string {
  try {
    return storage?.getItem(ORCHESTRATOR_PAGE_CONFIG.draftStorageKey) ?? "";
  } catch {
    return "";
  }
}

export function saveDraft(text: string, storage: StorageLike | undefined = defaultStorage()): void {
  try {
    if (!storage) return;
    if (text) storage.setItem(ORCHESTRATOR_PAGE_CONFIG.draftStorageKey, text);
    else storage.removeItem(ORCHESTRATOR_PAGE_CONFIG.draftStorageKey);
  } catch {
    /* storage unavailable (private mode): draft stays in memory only */
  }
}

export function formatStreamsOption(s: DelegateStreams): string {
  return s === "auto" ? "Auto" : s === "unlimited" ? "Unlimited" : String(s);
}

/** Escape closes the delegate menu first; only with the menu closed does it go back. */
export function escapeAction(menuOpen: boolean): "close-menu" | "back" {
  return menuOpen ? "close-menu" : "back";
}

/** Incoming (non-user) entries newer than the last seq the reader has seen. */
export function countUnread(entries: readonly StreamEntry[], seenSeq: number): number {
  return entries.filter((e) => e.seq > seenSeq && e.kind !== "user").length;
}

/** The "↓ New" chip shows only when scrolled up and something unread arrived. */
export function showNewChip(atBottom: boolean, unread: number): boolean {
  return !atBottom && unread > 0;
}

/** True when the scroller is within `thresholdPx` of its bottom. */
export function isNearBottom(
  m: { scrollTop: number; scrollHeight: number; clientHeight: number },
  thresholdPx: number = ORCHESTRATOR_PAGE_CONFIG.bottomThresholdPx,
): boolean {
  return m.scrollHeight - m.scrollTop - m.clientHeight <= thresholdPx;
}

function defaultLocalStorage(): StorageLike | undefined {
  try {
    return typeof localStorage === "undefined" ? undefined : localStorage;
  } catch {
    return undefined;
  }
}

/** Load persisted collapsed state for the inline execution/trace stage card. */
export function loadStageCollapsed(
  defaultCollapsed: boolean = false,
  storage: StorageLike | undefined = defaultLocalStorage(),
): boolean {
  try {
    const raw = storage?.getItem(ORCHESTRATOR_PAGE_CONFIG.stageCollapsedStorageKey);
    if (raw === "true") return true;
    if (raw === "false") return false;
    return defaultCollapsed;
  } catch {
    return defaultCollapsed;
  }
}

/** Persist collapsed state for the inline execution/trace stage card. */
export function saveStageCollapsed(
  collapsed: boolean,
  storage: StorageLike | undefined = defaultLocalStorage(),
): void {
  try {
    storage?.setItem(ORCHESTRATOR_PAGE_CONFIG.stageCollapsedStorageKey, collapsed ? "true" : "false");
  } catch {
    /* storage unavailable (private mode): collapsed state stays in memory only */
  }
}

/** Derive an inline execution/trace stage card from delegate stream entries when none is explicitly provided. */
export function deriveExecutionStage(entries: readonly StreamEntry[]): ExecutionStageCardData | null {
  const delegates = entries.filter((e) => e.kind === "delegate");
  if (delegates.length === 0) return null;
  return {
    title: ORCHESTRATOR_PAGE_CONFIG.defaultStageTitle,
    items: delegates.map((e) => ({
      id: e.agent ?? `delegate-${e.seq}`,
      label: e.agent ?? "agent",
      status: e.status,
      detail: e.text,
      isSubagent: true,
    })),
  };
}

/** Compact summary count for the inline execution/trace stage card header. */
export function formatStageSummary(items: readonly ExecutionStageItem[]): string {
  const total = items.length;
  const active = items.filter((item) => {
    const normalized = item.status?.trim().toLowerCase();
    return normalized === "working" || normalized === "running" || normalized === "starting";
  }).length;
  if (active > 0) {
    return `${active} active · ${total} total`;
  }
  return `${total} ${total === 1 ? "step" : "steps"}`;
}
