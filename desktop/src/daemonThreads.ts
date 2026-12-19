import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "./api";
import {
  browserAppendThreadMessage,
  browserCancelDelegate,
  browserChangeThread,
  browserCreateDelegate,
  browserCreateThread,
  browserGetDelegate,
  browserGetThread,
  browserGetThreadPage,
  browserListDelegates,
  browserListThreads,
  browserSendHarnessPrompt,
  browserSendWebPrompt,
  browserTranscribeAudio,
  browserUploadAttachment,
  shouldUseBrowserDaemonTransport,
  type WebPromptRequest,
} from "./browserDaemonTransport";
import { isObj } from "./daemonValues";
export * from "./daemonEvents";

// ------------------------------------------------------------------------------------------------------------
// Migration PR 1: fw-daemon HTTP v1 routes (threads, delegates, harness prompt, and typed SSE stream).

export type ThreadMessageRole = "user" | "assistant" | "system" | "delegate";

export interface DaemonThreadMessage {
  id: string;
  role: ThreadMessageRole;
  content: string;
  created_at: string;
  finish_reason?: string | null;
  partial?: boolean;
  metadata?: Record<string, unknown> | null;
  rag_trace?: unknown;
  rag?: unknown;
  rag_context_preview?: string | null;
}

export interface DaemonThreadClearEvent {
  cleared_at: string;
  cleared_count: number;
  handoff_message_id: string;
}

export interface DaemonThreadRecord {
  id: string;
  source?: string;
  traces?: readonly unknown[];
  project_id?: string | null;
  title: string;
  provider: string;
  model: string;
  effort?: string;
  created_at: string;
  updated_at: string;
  messages: DaemonThreadMessage[];
  clear_events?: DaemonThreadClearEvent[];
  /** `"main"` marks the permanent Main Console thread. */
  role?: string;
  pinned?: boolean;
  starred?: boolean;
  archived?: boolean;
}

export type ThreadPatch = Partial<Pick<DaemonThreadRecord, "title" | "pinned" | "starred" | "archived">>;
export type ThreadChange = { type: "update"; patch: ThreadPatch } | { type: "delete" };
export type ThreadPresentation = Required<Pick<DaemonThreadRecord, "id" | "title" | "pinned" | "starred" | "archived">>;

export interface DaemonThreadPage {
  thread: DaemonThreadRecord;
  older_cursor: string | null;
  has_more: boolean;
}

export interface CreateThreadRequest {
  id?: string;
  title: string;
  provider: string;
  model: string;
}

export interface AppendThreadMessageRequest {
  id?: string;
  role: ThreadMessageRole;
  content: string;
  finish_reason?: string;
  partial?: boolean;
  metadata?: Record<string, unknown>;
}

export interface AppendThreadMessageResponse {
  message: DaemonThreadMessage;
  thread: DaemonThreadRecord;
}

export type DelegateState = "starting" | "working" | "completed" | "failed" | "cancelled" | "blocked" | "no_change";

export interface DaemonDelegateRun {
  id: string;
  parent_thread_id: string;
  provider: string;
  model: string;
  title?: string;
  effort?: string;
  started_at?: string;
  completed_at?: string;
  worktree?: string | null;
  state: DelegateState;
  summary?: string | null;
  updated_at: string;
}

export interface CreateDelegateRequest {
  text_only?: boolean;
  permission_mode?: "read_only";
  id?: string;
  parent_thread_id: string;
  provider: string;
  model: string;
  prompt: string;
  worktree?: string;
}

export interface CreateDelegateResponse {
  delegate: DaemonDelegateRun;
  command_plan?: unknown;
}

export interface HarnessPromptRequest {
  target: string;
  model: string;
  prompt: string;
  system?: string;
  max_tokens?: number;
  temperature?: number;
  thread_id?: string;
  max_context_bytes?: number;
}

export interface HarnessTokenUsage {
  prompt_tokens: number | null;
  completion_tokens: number | null;
  total_tokens: number | null;
}

export interface HarnessPromptResponse {
  request_id: string;
  target: string;
  model: string;
  content: string;
  finish_reason: string | null;
  usage: HarnessTokenUsage;
  elapsed_ms: number;
  rag_trace?: unknown;
  rag?: unknown;
  rag_context_preview?: string | null;
}

export function listDaemonThreads(): Promise<DaemonThreadRecord[]> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserListThreads();
  }
  return invoke<DaemonThreadRecord[]>("daemon_list_threads");
}

export function createDaemonThread(payload: CreateThreadRequest): Promise<DaemonThreadRecord> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserCreateThread(payload);
  }
  return invoke<DaemonThreadRecord>("daemon_create_thread", { payload });
}

export async function changeDaemonThread(id: string, change: ThreadChange): Promise<ThreadPresentation | null> {
  const result: unknown = shouldUseBrowserDaemonTransport(isLiveTauri())
    ? await browserChangeThread(id, change)
    : await invoke("daemon_change_thread", { id, change });
  if (change.type === "delete" && isObj(result) && result.ok === true) return null;
  if (change.type === "update" && isObj(result) && result.id === id && typeof result.title === "string"
    && typeof result.pinned === "boolean" && typeof result.starred === "boolean" && typeof result.archived === "boolean") {
    return { id, title: result.title, pinned: result.pinned, starred: result.starred, archived: result.archived };
  }
  throw new Error("The daemon returned an invalid thread update.");
}

export function getDaemonThread(id: string): Promise<DaemonThreadRecord> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetThread(id);
  }
  return invoke<DaemonThreadRecord>("daemon_get_thread", { id });
}

export function getDaemonThreadPage(id: string, cursor: string | null = null): Promise<DaemonThreadPage> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetThreadPage(id, cursor);
  }
  return invoke<DaemonThreadPage>("daemon_get_thread_page", { id, cursor });
}

export function appendDaemonThreadMessage(
  id: string,
  payload: AppendThreadMessageRequest,
): Promise<AppendThreadMessageResponse> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserAppendThreadMessage(id, payload);
  }
  return invoke<AppendThreadMessageResponse>("daemon_append_thread_message", { id, payload });
}

export function listDaemonDelegates(): Promise<DaemonDelegateRun[]> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserListDelegates();
  }
  return invoke<DaemonDelegateRun[]>("daemon_list_delegates");
}

export function createDaemonDelegate(payload: CreateDelegateRequest): Promise<CreateDelegateResponse> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserCreateDelegate(payload);
  }
  return invoke<CreateDelegateResponse>("daemon_create_delegate", { payload });
}

export function getDaemonDelegate(id: string): Promise<DaemonDelegateRun> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetDelegate(id);
  }
  return invoke<DaemonDelegateRun>("daemon_get_delegate", { id });
}

export function cancelDaemonDelegate(id: string, reason?: string): Promise<DaemonDelegateRun> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserCancelDelegate(id, reason);
  }
  return invoke<DaemonDelegateRun>("daemon_cancel_delegate", { id, reason: reason ?? null });
}

export function sendDaemonHarnessPrompt(payload: HarnessPromptRequest): Promise<HarnessPromptResponse> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserSendHarnessPrompt(payload);
  }
  return invoke<HarnessPromptResponse>("daemon_harness_prompt", { payload });
}

export function sendDaemonWebPrompt(payload: WebPromptRequest): Promise<Record<string, unknown>> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) return browserSendWebPrompt(payload);
  return invoke<Record<string, unknown>>("daemon_web_prompt", { payload });
}

export function uploadDaemonAttachment(dataUrl: string, name?: string) {
  return browserUploadAttachment(dataUrl, name);
}

export function transcribeDaemonAudio(dataUrl: string): Promise<string> {
  return browserTranscribeAudio(dataUrl);
}
