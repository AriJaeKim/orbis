import { CARBON } from "../../carbon";
import type { TranscriptMedia } from "../../threadTranscript";
import type { RagTraceData } from "../rag-trace";

export type ProviderFamily = "auto" | "claude" | "codex" | "codex_api" | "gemini" | "antigravity" | "openrouter";

export type EffortLevel =
  | "auto"
  | "low"
  | "medium"
  | "high"
  | "xhigh"
  | "max"
  | "ultra"
  | "persistent"
  | "ultrathink";

export type AutoDelegatePreset = 2 | 4 | 8 | 16 | "auto" | "unlimited";

export const PROVIDER_FAMILIES: readonly { value: ProviderFamily; label: string }[] = [
  { value: "auto", label: "Auto" },
  { value: "claude", label: "Claude" },
  { value: "codex", label: "Codex" },
  { value: "codex_api", label: "Codex API Key" },
  { value: "gemini", label: "Gemini" },
  { value: "antigravity", label: "Antigravity" },
  { value: "openrouter", label: "OpenRouter" },
] as const;

const CODEX_MODELS = [
  { value: "auto", label: "Auto" },
  { value: "gpt-6.3-astra", label: "GPT-6.3 Astra" },
  { value: "gpt-6.2-sol", label: "GPT-6.2 Sol" },
  { value: "gpt-6.2-astra", label: "GPT-6.2 Astra" },
  { value: "gpt-6.1-terra", label: "GPT-6.1 Terra" },
  { value: "gpt-6-luna", label: "GPT-6 Luna" },
] as const;

export const MODELS_BY_FAMILY: Readonly<Record<ProviderFamily, readonly { value: string; label: string }[]>> = {
  auto: [{ value: "auto", label: "Auto" }],
  claude: [
    { value: "auto", label: "Auto" },
    { value: "claude-opus-5-5", label: "Claude Opus 5.5" },
    { value: "claude-sonnet-5-5", label: "Claude Sonnet 5.5" },
    { value: "claude-fable-5-2", label: "Claude Fable 5.2" },
    { value: "claude-haiku-5-5", label: "Claude Haiku 5.5" },
  ],
  codex: CODEX_MODELS,
  codex_api: CODEX_MODELS,
  gemini: [
    { value: "auto", label: "Auto" },
    { value: "gemini-4-neon", label: "Gemini 4 Neon" },
    { value: "gemini-helium", label: "Gemini Helium" },
    { value: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen" },
    CARBON,
  ],
  antigravity: [
    { value: "auto", label: "Auto" },
    { value: "gemini-4-neon", label: "Gemini 4 Neon" },
    { value: "gemini-helium", label: "Gemini Helium" },
    { value: "gemini-4-hydrogen", label: "Gemini 4 Hydrogen" },
    CARBON,
  ],
  openrouter: [
    { value: "auto", label: "Auto" },
    { value: "openrouter/auto", label: "OpenRouter Auto" },
  ],
};

export const EFFORT_LEVELS: readonly { value: EffortLevel; label: string }[] = [
  { value: "auto", label: "Auto" },
  { value: "low", label: "Low" },
  { value: "medium", label: "Medium" },
  { value: "high", label: "High" },
  { value: "xhigh", label: "XHigh" },
  { value: "max", label: "Max" },
  { value: "ultra", label: "Ultra" },
  { value: "persistent", label: "Persistent" },
  { value: "ultrathink", label: "Ultrathink" },
] as const;

export type ClarifyMode = "off" | "quick" | "deep";

export const CLARIFY_MODES: readonly { value: ClarifyMode; label: string }[] = [
  { value: "off", label: "Off" },
  { value: "quick", label: "Quick" },
  { value: "deep", label: "Deep" },
] as const;

export const AUTO_DELEGATE_PRESETS: readonly { value: AutoDelegatePreset; label: string }[] = [
  { value: 2, label: "2" },
  { value: 4, label: "4" },
  { value: 8, label: "8" },
  { value: 16, label: "16" },
  { value: "auto", label: "Auto" },
  { value: "unlimited", label: "Unlimited" },
] as const;

/** Matches fw-daemon/src/phone_pwa.rs DEFAULT_MAX_ATTACHMENT_BYTES (10 MiB). */
export const MAX_ATTACHMENT_BYTES = 10 * 1024 * 1024;

export interface SafeAttachment {
  id: string;
  filename: string;
  sizeBytes: number;
  mimeType?: string;
  sha256?: string;
}

export type VoiceNodeStatus = "ready" | "listening" | "unavailable";

export interface VoiceNodeState {
  status: VoiceNodeStatus;
  engine: string;
  endpointLabel?: string;
}

export type ToolCallKind = "tool" | "diff" | "approval";

export type ToolCallStatus =
  | "pending_approval"
  | "approved"
  | "rejected"
  | "running"
  | "completed"
  | "failed";

export interface ToolCallCard {
  id: string;
  toolName: string;
  summary: string;
  kind: ToolCallKind;
  status: ToolCallStatus;
  argsPreview?: string;
  diffLines?: readonly string[];
  collapsed?: boolean;
  decidedAt?: string;
}

export type ChatRole = "user" | "assistant" | "system";

/**
 * Delivery state of a user submission.
 * - waiting: local FIFO, no request sent yet.
 * - steering: waiting on the daemon to confirm queueing.
 * - steered: the runner confirmed it joined the current turn.
 * - queued: queued for the current turn, consumption unconfirmed.
 * - pending: sent, host has not yet accepted it (provisional).
 * - accepted: host accepted it; later failures keep the accepted status and partial output.
 * - rejected: host explicitly refused it before acceptance (safe to restore to the composer).
 * - unknown: no acknowledgement either way; it may or may not have been delivered. Never auto-retried.
 */
export type SubmissionDelivery = "waiting" | "steering" | "steered" | "queued" | "pending" | "accepted" | "rejected" | "unknown";

export interface ChatMessage extends TranscriptMedia {
  id: string;
  role: ChatRole;
  text: string;
  createdAt: string;
  streaming?: boolean;
  attachments?: readonly SafeAttachment[];
  toolCalls?: readonly ToolCallCard[];
  /** User messages only. */
  delivery?: SubmissionDelivery;
  /** Host or transport reason for a rejected / unknown delivery. */
  deliveryReason?: string;
  /** Only recorded turns support an idempotent manual retry. */
  clientRequestId?: string;
  /** Last persisted row already visible before this submission. */
  afterRecordedId?: string;
  /** End of the local send window for a recorded prompt. */
  submissionEndedAtMs?: number;
  /** True once a failed submission has been restored to the composer. */
  restored?: boolean;
  /** Assistant messages only: the run failed after acceptance; text is the retained partial output. */
  interrupted?: boolean;
  /** Optional real daemon RAG retrieval trace (shown only in Engineer & Complex modes). */
  ragTrace?: RagTraceData;
}

export interface ContextUsage {
  /** Null when unknown; never coerced to 0. */
  usedTokens: number | null;
  /** Null when unknown; never coerced to 0. */
  windowTokens: number | null;
  compacting: boolean;
  clearing: boolean;
  lastHandoffSummary: string | null;
}

export interface ComposerConfig {
  family: ProviderFamily;
  model: string;
  effort: EffortLevel;
  autoDelegate: AutoDelegatePreset;
  clarify: ClarifyMode;
  saveToBacklog: boolean;
}

export interface LiveChatState {
  threadId: string;
  messages: readonly ChatMessage[];
  draft: string;
  retryOf?: string;
  attachments: readonly SafeAttachment[];
  attachmentError: string | null;
  config: ComposerConfig;
  autoDelegateOpen: boolean;
  toolsOpen: boolean;
  streamingRunId: string | null;
  context: ContextUsage;
  voice: VoiceNodeState;
  statusNotice: string | null;
  error: string | null;
}

export interface ClearHandoffResponse {
  threadId: string;
  handoffSummary: string | null;
  usedTokens?: number | null;
}

export interface ChatRunScope {
  threadId: string;
  runId: string;
  messageId: string;
}

export type ChatStreamEvent = ChatRunScope & (
  | { type: "uploaded"; uploadIds: string[] }
  | { type: "accepted"; uploadIds?: string[] }
  | { type: "rejected"; reason?: string }
  | { type: "chunk"; chunk: string }
  | { type: "tool_call"; card: ToolCallCard }
  | { type: "complete"; notice?: string }
  | { type: "error"; error: string }
);

export interface ChatSendRequest extends ChatRunScope {
  prompt: string;
  config: ComposerConfig;
  attachments: readonly SafeAttachment[];
  /** Workbench only. File bytes stay out of the transcript and prompt payload. */
  files?: readonly File[];
  clientRequestId?: string;
  signal: AbortSignal;
  onStreamEvent: (event: ChatStreamEvent) => void;
}

/** Acknowledge only after the host authorizes and records the decision for this tool call. */
export type ToolDecisionHandler = (scope: {
  threadId: string;
  runId: string;
  toolCallId: string;
}) => Promise<{ acknowledged: true }>;

/** Throw from `onSend` when the host refuses a submission before accepting it. */
export class ChatSubmissionRejectedError extends Error {
  constructor(message = "The host rejected this message before accepting it.") {
    super(message);
    this.name = "ChatSubmissionRejectedError";
  }
}
