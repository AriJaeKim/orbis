import { indexedImages } from "../../threadTranscript";
import { MAX_COMPOSER_FILE_BYTES } from "../../composerUploads";
import { modelEffort } from "../../carbon";
import {
  MAX_ATTACHMENT_BYTES,
  type AutoDelegatePreset,
  type ClarifyMode,
  type ChatMessage,
  type ClearHandoffResponse,
  type ComposerConfig,
  type ContextUsage,
  type EffortLevel,
  type LiveChatState,
  type ProviderFamily,
  type SafeAttachment,
  type ToolCallCard,
  type VoiceNodeState,
} from "./types";

/** Windows DOS device names refused by fw-daemon safe attachment handling (#1118). */
const RESERVED_WINDOWS_NAMES = new Set([
  "CON", "PRN", "AUX", "NUL",
  "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9",
  "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
]);

const MAX_FILENAME_CHARS = 180;
const CONTROL_CHARS_RE = /[\u0000-\u001F\u007F]/g;

export const DEFAULT_COMPOSER_CONFIG: ComposerConfig = {
  family: "auto",
  model: "auto",
  effort: "auto",
  autoDelegate: "auto",
  clarify: "off",
  saveToBacklog: false,
};

export const DEFAULT_VOICE_STATE: VoiceNodeState = {
  status: "ready",
  engine: "Whisper (Local Edge)",
};

export const DEFAULT_CONTEXT_USAGE: ContextUsage = {
  usedTokens: null,
  windowTokens: 200_000,
  compacting: false,
  clearing: false,
  lastHandoffSummary: null,
};

export function createInitialLiveChatState(
  threadId: string,
  overrides: Partial<Omit<LiveChatState, "threadId">> = {},
): LiveChatState {
  const config = { ...DEFAULT_COMPOSER_CONFIG, ...overrides.config };
  config.effort = modelEffort(config.model, config.effort);
  return {
    threadId,
    messages: overrides.messages ?? [],
    draft: overrides.draft ?? "",
    attachments: overrides.attachments ?? [],
    attachmentError: overrides.attachmentError ?? null,
    config,
    autoDelegateOpen: overrides.autoDelegateOpen ?? false,
    toolsOpen: overrides.toolsOpen ?? false,
    streamingRunId: overrides.streamingRunId ?? null,
    context: { ...DEFAULT_CONTEXT_USAGE, ...overrides.context },
    voice: { ...DEFAULT_VOICE_STATE, ...overrides.voice },
    statusNotice: overrides.statusNotice ?? null,
    error: overrides.error ?? null,
  };
}

/**
 * Extract a safe display basename from an untrusted filename:
 * strips directory components, control chars, leading dots, and rejects Windows reserved names.
 */
export function sanitizeAttachmentFilename(raw: string): string | null {
  const withoutControls = raw.replace(CONTROL_CHARS_RE, "").trim();
  if (!withoutControls) return null;

  const segments = withoutControls.split(/[\\/]+/).filter(Boolean);
  const base = (segments[segments.length - 1] ?? "").replace(/^\.+/, "").trim();
  if (!base || base === "." || base === "..") return null;

  const stem = base.split(".")[0]?.toUpperCase() ?? "";
  if (RESERVED_WINDOWS_NAMES.has(stem)) return null;

  return base.length > MAX_FILENAME_CHARS ? base.slice(0, MAX_FILENAME_CHARS) : base;
}

export type AttachmentValidation =
  | { ok: true; attachment: SafeAttachment }
  | { ok: false; reason: string };

export function validateAttachment(candidate: {
  id: string;
  filename: string;
  sizeBytes: number;
  mimeType?: string;
  sha256?: string;
}, recordedThread = false): AttachmentValidation {
  const limit = recordedThread ? MAX_COMPOSER_FILE_BYTES : MAX_ATTACHMENT_BYTES;
  const safeName = sanitizeAttachmentFilename(candidate.filename);
  if (!safeName) {
    return { ok: false, reason: "Attachment filename is invalid or uses a reserved device name." };
  }
  if (!Number.isFinite(candidate.sizeBytes) || candidate.sizeBytes < 0) {
    return { ok: false, reason: "Attachment size is invalid." };
  }
  if (candidate.sizeBytes > limit) {
    return {
      ok: false,
      reason: `Attachment "${safeName}" exceeds the ${formatBytes(limit)} limit.`,
    };
  }
  return {
    ok: true,
    attachment: {
      id: candidate.id,
      filename: safeName,
      sizeBytes: Math.floor(candidate.sizeBytes),
      mimeType: candidate.mimeType,
      sha256: candidate.sha256,
    },
  };
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "Unknown size";
  if (bytes < 1024) return `${Math.floor(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function formatTokenCount(tokens: number | null): string {
  if (tokens === null || !Number.isFinite(tokens) || tokens < 0) return "Unknown";
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1_000) return `${(tokens / 1_000).toFixed(1)}k`;
  return `${Math.round(tokens)}`;
}

export function contextUsagePct(usedTokens: number | null, windowTokens: number | null): number | null {
  if (
    usedTokens === null ||
    windowTokens === null ||
    !Number.isFinite(usedTokens) ||
    !Number.isFinite(windowTokens) ||
    usedTokens < 0 ||
    windowTokens <= 0
  ) {
    return null;
  }
  return Math.min(100, Math.max(0, Math.round((usedTokens / windowTokens) * 100)));
}

export function formatContextMeter(usedTokens: number | null, windowTokens: number | null): string {
  const used = formatTokenCount(usedTokens);
  const win = formatTokenCount(windowTokens);
  const pct = contextUsagePct(usedTokens, windowTokens);
  return pct === null ? `${used} / ${win}` : `${used} / ${win} (${pct}%)`;
}

export function formatAutoDelegateLabel(preset: AutoDelegatePreset): string {
  if (preset === "auto") return "Auto";
  if (preset === "unlimited") return "Unlimited";
  return `${preset}x`;
}

export function shouldSendOnKeyDown(key: string, shiftKey: boolean, isComposing = false): boolean {
  return key === "Enter" && !shiftKey && !isComposing;
}

export type LiveChatAction =
  | { type: "RETIRE_RECORDED_MESSAGES"; ids: ReadonlySet<string> }
  | { type: "SET_DRAFT"; draft: string }
  | { type: "SET_FAMILY"; family: ProviderFamily }
  | { type: "SET_MODEL"; model: string }
  | { type: "SET_EFFORT"; effort: EffortLevel }
  | { type: "TOGGLE_AUTO_DELEGATE_POPOVER"; open?: boolean }
  | { type: "TOGGLE_TOOLS_POPOVER"; open?: boolean }
  | { type: "SET_CLARIFY"; mode: ClarifyMode }
  | { type: "SET_SAVE_TO_BACKLOG"; on: boolean }
  | { type: "SET_AUTO_DELEGATE"; preset: AutoDelegatePreset }
  | { type: "ADD_ATTACHMENT"; recordedThread?: boolean; candidate: { id: string; filename: string; sizeBytes: number; mimeType?: string; sha256?: string } }
  | { type: "REMOVE_ATTACHMENT"; id: string }
  | {
      type: "SEND_PROMPT";
      waiting?: boolean;
      restoringParent?: boolean;
      clientRequestId?: string;
      afterRecordedId?: string;
      runId: string;
      userMessageId: string;
      assistantMessageId: string;
      createdAt: string;
    }
  | { type: "START_WAITING"; userMessageId: string; assistantMessageId: string; runId: string; createdAt: string; afterRecordedId?: string }
  | { type: "STEER_STATUS"; userMessageId: string; delivery: "steering" | "steered" | "queued" | "waiting" | "unknown" | "rejected"; reason?: string }
  | { type: "SUBMISSION_UPLOADED"; userMessageId: string; uploadIds: string[] }
  | { type: "SUBMISSION_ACCEPTED"; userMessageId: string; uploadIds?: string[]; endedAtMs: number }
  | { type: "SUBMISSION_FAILED"; userMessageId: string; assistantMessageId: string; outcome: "rejected" | "unknown"; reason: string; endedAtMs: number }
  | { type: "STREAM_INTERRUPTED"; assistantMessageId: string; reason: string }
  | { type: "RESTORE_SUBMISSION"; messageId: string }
  | { type: "APPEND_STREAM_CHUNK"; messageId: string; chunk: string }
  | { type: "UPSERT_TOOL_CALL"; messageId: string; card: ToolCallCard }
  | { type: "TOGGLE_TOOL_CARD"; messageId: string; cardId: string }
  | { type: "DECIDE_TOOL_APPROVAL"; messageId: string; cardId: string; decision: "approved" | "rejected"; decidedAt: string }
  | { type: "COMPLETE_STREAM"; messageId: string; notice?: string }
  | { type: "CANCEL_RUN" }
  | { type: "SET_CONTEXT_USAGE"; usedTokens: number | null; windowTokens?: number | null }
  | { type: "COMPACT_START" }
  | { type: "COMPACT_DONE"; usedTokens: number | null; notice?: string }
  | { type: "COMPACT_FAILED"; error: string }
  | { type: "CLEAR_HANDOFF_START" }
  | { type: "CLEAR_HANDOFF_DONE"; handoffSummary: string | null; usedTokens?: number | null; createdAt: string; messageId: string }
  | { type: "CLEAR_HANDOFF_FAILED"; error: string }
  | { type: "SET_VOICE_STATE"; voice: VoiceNodeState }
  | { type: "SET_ERROR"; error: string | null }
  | { type: "SET_NOTICE"; notice: string | null };

export function liveChatReducer(state: LiveChatState, action: LiveChatAction): LiveChatState {
  switch (action.type) {
    case "RETIRE_RECORDED_MESSAGES":
      return { ...state, messages: state.messages.filter(message => !action.ids.has(message.id)) };

    case "SET_DRAFT":
      return { ...state, draft: action.draft, error: null };

    case "SET_FAMILY":
      return {
        ...state,
        config: { ...state.config, family: action.family, model: "auto" },
      };

    case "SET_MODEL":
      return {
        ...state,
        config: { ...state.config, model: action.model, effort: modelEffort(action.model, state.config.effort) },
      };

    case "SET_EFFORT":
      return {
        ...state,
        config: { ...state.config, effort: modelEffort(state.config.model, action.effort) },
      };

    case "TOGGLE_AUTO_DELEGATE_POPOVER": {
      const open = action.open ?? !state.autoDelegateOpen;
      // Only one popover at a time so they can never overlap or collide.
      return { ...state, autoDelegateOpen: open, toolsOpen: open ? false : state.toolsOpen };
    }

    case "TOGGLE_TOOLS_POPOVER": {
      const open = action.open ?? !state.toolsOpen;
      return { ...state, toolsOpen: open, autoDelegateOpen: open ? false : state.autoDelegateOpen };
    }

    case "SET_CLARIFY":
      return { ...state, config: { ...state.config, clarify: action.mode } };

    case "SET_SAVE_TO_BACKLOG":
      return { ...state, config: { ...state.config, saveToBacklog: action.on } };

    case "SET_AUTO_DELEGATE":
      return {
        ...state,
        config: { ...state.config, autoDelegate: action.preset },
        autoDelegateOpen: false,
      };

    case "ADD_ATTACHMENT": {
      const checked = validateAttachment(action.candidate, action.recordedThread);
      if (!checked.ok) {
        return { ...state, attachmentError: checked.reason };
      }
      if (state.attachments.some((item) => item.id === checked.attachment.id)) {
        return { ...state, attachmentError: null };
      }
      return {
        ...state,
        attachments: [...state.attachments, checked.attachment],
        attachmentError: null,
      };
    }

    case "REMOVE_ATTACHMENT":
      return {
        ...state,
        attachments: state.attachments.filter((item) => item.id !== action.id),
        attachmentError: null,
      };

    case "SEND_PROMPT": {
      const trimmed = state.draft.trim();
      if (!trimmed && state.attachments.length === 0) return state;
      if (!action.waiting && state.streamingRunId !== null) return state;

      const userMessage: ChatMessage = {
        id: action.userMessageId,
        role: "user",
        text: trimmed,
        createdAt: action.createdAt,
        attachments: state.attachments.length > 0 ? [...state.attachments] : undefined,
        delivery: action.waiting ? "waiting" : "pending",
        clientRequestId: action.clientRequestId,
        afterRecordedId: action.afterRecordedId,
      };
      const assistantMessage: ChatMessage = {
        id: action.assistantMessageId,
        role: "assistant",
        text: "",
        createdAt: action.createdAt,
        streaming: true,
      };
      const messages = state.messages.filter(msg => !action.clientRequestId || msg.clientRequestId !== action.clientRequestId);
      const firstWaiting = action.restoringParent ? messages.findIndex(msg => msg.delivery === "waiting") : -1;
      if (firstWaiting >= 0) messages.splice(firstWaiting, 0, userMessage);
      else messages.push(userMessage);
      if (!action.waiting) messages.push(assistantMessage);
      return {
        ...state,
        messages,
        draft: "",
        retryOf: undefined,
        attachments: [],
        attachmentError: null,
        streamingRunId: action.waiting ? state.streamingRunId : action.runId,
        autoDelegateOpen: false,
        toolsOpen: false,
        statusNotice: null,
        error: null,
      };
    }

    case "START_WAITING": {
      const index = state.messages.findIndex(msg => msg.id === action.userMessageId && msg.delivery === "waiting");
      if (index < 0 || state.streamingRunId !== null) return state;
      const messages = [...state.messages];
      messages[index] = { ...messages[index], delivery: "pending", createdAt: action.createdAt,
        afterRecordedId: action.afterRecordedId };
      messages.splice(index + 1, 0, {
        id: action.assistantMessageId, role: "assistant", text: "", createdAt: action.createdAt, streaming: true,
      });
      return { ...state, messages, streamingRunId: action.runId };
    }

    case "STEER_STATUS": {
      const messages = state.messages.map(msg => msg.id !== action.userMessageId ? msg : {
        ...msg, delivery: action.delivery, deliveryReason: action.reason,
        // Never turn a lost steer acknowledgement into a recorded prompt retry.
        clientRequestId: action.delivery === "waiting" || action.delivery === "steering" ? msg.clientRequestId : undefined,
      });
      return { ...state, messages, error: action.reason ?? state.error };
    }

    case "SUBMISSION_UPLOADED":
    case "SUBMISSION_ACCEPTED": {
      let changed = false;
      const messages = state.messages.map((msg) => {
        if (msg.id !== action.userMessageId || msg.delivery !== "pending") return msg;
        changed = true;
        const images = action.uploadIds && indexedImages({ metadata: { upload_ids: action.uploadIds } });
        if (action.type === "SUBMISSION_UPLOADED") return images?.length ? { ...msg, images } : msg;
        return { ...msg, delivery: "accepted" as const, submissionEndedAtMs: action.endedAtMs, ...(images?.length ? { images } : {}) };
      });
      return changed ? { ...state, messages } : state;
    }

    case "SUBMISSION_FAILED": {
      const target = state.messages.find((msg) => msg.id === action.userMessageId);
      if (target?.delivery !== "pending") return state;
      const messages = state.messages
        // The provisional assistant placeholder never produced output; drop it.
        .filter((msg) => !(msg.id === action.assistantMessageId && msg.text === "" && !msg.toolCalls?.length))
        .map((msg) =>
          msg.id === action.userMessageId
            ? { ...msg, delivery: action.outcome, deliveryReason: action.reason, submissionEndedAtMs: action.endedAtMs }
            : msg.id === action.assistantMessageId
              ? { ...msg, streaming: false }
              : msg,
        );
      return { ...state, messages, streamingRunId: null, error: action.reason };
    }

    case "STREAM_INTERRUPTED": {
      // Accepted run failed mid-flight: keep partial output, mark it interrupted.
      const messages = state.messages.map((msg) =>
        msg.id === action.assistantMessageId ? { ...msg, streaming: false, interrupted: true } : msg,
      );
      return { ...state, messages, streamingRunId: null, error: action.reason };
    }

    case "RESTORE_SUBMISSION": {
      const target = state.messages.find((msg) => msg.id === action.messageId);
      if (target?.role !== "user" || target.restored) return state;
      if (target.delivery === "unknown" && target.clientRequestId) {
        if (state.draft.trim() || state.attachments.length) {
          return { ...state, error: "Finish or clear your newer draft before restoring an unconfirmed message." };
        }
      } else if (target.delivery !== "rejected") return state;
      const restoredAttachments = target.attachments ?? [];
      const known = new Set(restoredAttachments.map((att) => att.id));
      // Never overwrite a newer draft: restored prompt goes first, newer text is appended.
      const newer = state.draft;
      const draft = !newer.trim() ? target.text : !target.text ? newer : `${target.text}\n\n${newer}`;
      return {
        ...state,
        draft,
        retryOf: target.id,
        attachments: [...restoredAttachments, ...state.attachments.filter((att) => !known.has(att.id))],
        attachmentError: null,
        messages: state.messages.map((msg) => (msg.id === action.messageId ? { ...msg, restored: true } : msg)),
        statusNotice: newer.trim() ? "Restored message above your newer draft." : "Message restored to the composer.",
        error: null,
      };
    }

    case "APPEND_STREAM_CHUNK": {
      if (!action.chunk) return state;
      let changed = false;
      const nextMessages = state.messages.map((msg) => {
        if (msg.id !== action.messageId) return msg;
        changed = true;
        return { ...msg, text: msg.text + action.chunk };
      });
      return changed ? { ...state, messages: nextMessages } : state;
    }

    case "UPSERT_TOOL_CALL": {
      const nextMessages = state.messages.map((msg) => {
        if (msg.id !== action.messageId) return msg;
        const existing = msg.toolCalls ?? [];
        const idx = existing.findIndex((c) => c.id === action.card.id);
        const toolCalls =
          idx === -1
            ? [...existing, action.card]
            : existing.map((c, i) => (i === idx ? { ...c, ...action.card } : c));
        return { ...msg, toolCalls };
      });
      return { ...state, messages: nextMessages };
    }

    case "TOGGLE_TOOL_CARD": {
      const nextMessages = state.messages.map((msg) => {
        if (msg.id !== action.messageId || !msg.toolCalls) return msg;
        return {
          ...msg,
          toolCalls: msg.toolCalls.map((card) =>
            card.id === action.cardId ? { ...card, collapsed: !(card.collapsed ?? false) } : card,
          ),
        };
      });
      return { ...state, messages: nextMessages };
    }

    case "DECIDE_TOOL_APPROVAL": {
      const message = state.messages.find((msg) => msg.id === action.messageId);
      const card = message?.toolCalls?.find((tool) => tool.id === action.cardId);
      if (card?.status !== "pending_approval") return state;
      const nextMessages = state.messages.map((msg) => {
        if (msg.id !== action.messageId || !msg.toolCalls) return msg;
        return {
          ...msg,
          toolCalls: msg.toolCalls.map((card) => {
            if (card.id !== action.cardId || card.status !== "pending_approval") return card;
            return { ...card, status: action.decision, decidedAt: action.decidedAt };
          }),
        };
      });
      return {
        ...state,
        messages: nextMessages,
        statusNotice: action.decision === "approved" ? "Tool action approved." : "Tool action rejected.",
      };
    }

    case "COMPLETE_STREAM": {
      const nextMessages = state.messages.map((msg) =>
        msg.id === action.messageId ? { ...msg, streaming: false } : msg,
      );
      if (action.notice) {
        const messages = nextMessages.filter(msg => msg.id !== action.messageId || msg.text || msg.toolCalls?.length);
        return { ...state, messages, streamingRunId: null, statusNotice: action.notice };
      }
      return { ...state, messages: nextMessages, streamingRunId: null };
    }

    case "CANCEL_RUN": {
      if (state.streamingRunId === null) return state;
      const nextMessages = state.messages.map((msg) =>
        msg.streaming ? { ...msg, streaming: false } : msg,
      );
      return {
        ...state,
        messages: nextMessages,
        streamingRunId: null,
        statusNotice: "Run cancelled.",
      };
    }

    case "SET_CONTEXT_USAGE":
      return {
        ...state,
        context: {
          ...state.context,
          usedTokens: action.usedTokens,
          windowTokens: action.windowTokens !== undefined ? action.windowTokens : state.context.windowTokens,
        },
      };

    case "COMPACT_START":
      return {
        ...state,
        context: { ...state.context, compacting: true },
        error: null,
      };

    case "COMPACT_DONE":
      return {
        ...state,
        context: {
          ...state.context,
          compacting: false,
          usedTokens: action.usedTokens,
        },
        statusNotice: action.notice ?? "Thread context compacted.",
      };

    case "COMPACT_FAILED":
      return {
        ...state,
        context: { ...state.context, compacting: false },
        error: action.error,
      };

    case "CLEAR_HANDOFF_START":
      return {
        ...state,
        context: { ...state.context, clearing: true },
        error: null,
      };

    case "CLEAR_HANDOFF_DONE": {
      const handoffNote: ChatMessage = {
        id: action.messageId,
        role: "system",
        text: action.handoffSummary
          ? `Thread cleared with handoff: ${action.handoffSummary}`
          : "Thread cleared with handoff.",
        createdAt: action.createdAt,
      };
      return {
        ...state,
        messages: [handoffNote],
        streamingRunId: null,
        context: {
          ...state.context,
          clearing: false,
          usedTokens: action.usedTokens !== undefined ? action.usedTokens : null,
          lastHandoffSummary: action.handoffSummary,
        },
        statusNotice: "Thread cleared with handoff.",
      };
    }

    case "CLEAR_HANDOFF_FAILED":
      return {
        ...state,
        context: { ...state.context, clearing: false },
        error: action.error,
      };

    case "SET_VOICE_STATE":
      return { ...state, voice: action.voice };

    case "SET_ERROR":
      return { ...state, error: action.error };

    case "SET_NOTICE":
      return { ...state, statusNotice: action.notice };
  }
}

export interface ThreadApiOptions {
  baseUrl?: string;
  bearerToken?: string;
  fetchImpl?: typeof fetch;
}

const VALID_THREAD_ID_RE = /^[a-zA-Z0-9._:-]{1,128}$/;

export function isValidThreadId(threadId: string): boolean {
  return threadId !== "." && threadId !== ".." && VALID_THREAD_ID_RE.test(threadId);
}

/**
 * Calls `POST /v1/threads/:id/clear` to clear the thread and generate a handoff packet.
 */
export async function clearThreadWithHandoff(
  threadId: string,
  options: ThreadApiOptions = {},
): Promise<ClearHandoffResponse> {
  if (!isValidThreadId(threadId)) {
    throw new Error("Invalid thread ID.");
  }
  const transport = options.fetchImpl;
  if (typeof transport !== "function") {
    throw new Error("No transport configured for clearing thread with handoff.");
  }
  const base = (options.baseUrl ?? "").replace(/\/+$/, "");
  const url = `${base}/v1/threads/${encodeURIComponent(threadId)}/clear`;
  const headers: Record<string, string> = { "Content-Type": "application/json" };
  if (options.bearerToken) {
    headers.Authorization = `Bearer ${options.bearerToken}`;
  }
  const res = await transport(url, {
    method: "POST",
    headers,
    body: JSON.stringify({ handoff: true }),
  });
  if (!res.ok) {
    throw new Error(`Clear with handoff failed (HTTP ${res.status}).`);
  }
  let payload: Record<string, unknown> = {};
  try {
    const parsed: unknown = await res.json();
    if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
      payload = parsed as Record<string, unknown>;
    }
  } catch {
    // Empty 200/204 body is valid.
  }
  const handoffSummary =
    typeof payload.handoff_summary === "string"
      ? payload.handoff_summary
      : typeof payload.handoffSummary === "string"
        ? payload.handoffSummary
        : null;
  const usedTokens =
    typeof payload.used_tokens === "number" && Number.isFinite(payload.used_tokens)
      ? payload.used_tokens
      : typeof payload.usedTokens === "number" && Number.isFinite(payload.usedTokens)
        ? payload.usedTokens
        : null;
  return { threadId, handoffSummary, usedTokens };
}
