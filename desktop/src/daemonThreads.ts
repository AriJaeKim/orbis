import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "./api";
import {
  appendRequest,
  browserAppendThreadMessage,
  browserCancelDelegate,
  browserChangeThread,
  browserCreateDelegate,
  browserCreateThread,
  browserGetDelegate,
  browserGetThread,
  browserGetThreadPage,
  browserListDelegates,
  browserListThreadSummaries,
  browserListThreads,
  browserReadImage,
  browserSendHarnessPrompt,
  browserSendWebPrompt,
  browserTranscribeAudio,
  browserUploadAttachment,
  checkedAppendResponse,
  isValidResourceId,
  shouldUseBrowserDaemonTransport,
  type WebPromptRequest,
} from "./browserDaemonTransport";
import {
  checkedImageSource, imageDataUrl, uploadReceipt,
  type DaemonImageSource, type UploadedAttachment,
} from "./daemonMedia";
import { isObj } from "./daemonValues";
import { isChildLinkId, parseChildLink, type ThreadChildLink } from "./threadChildLinks";
import { checkSummaryCursor, parseSummaryPage, type DaemonThreadSummaryPage } from "./daemonThreadSummaries";
export type { DaemonThreadSummary, DaemonThreadSummaryPage } from "./daemonThreadSummaries";
export type { DaemonImageSource, UploadedAttachment } from "./daemonMedia";
export * from "./daemonEvents";

// ------------------------------------------------------------------------------------------------------------
// Migration PR 1: fw-daemon HTTP v1 routes (threads, delegates, harness prompt, and typed SSE stream).

export type ThreadMessageRole = "user" | "assistant" | "system" | "delegate";
type ThreadMessageMetadata = Record<string, unknown> & { upload_ids?: string[] };

export interface DaemonThreadMessage {
  id: string;
  role: ThreadMessageRole;
  content: string;
  created_at: string;
  finish_reason?: string | null;
  partial?: boolean;
  metadata?: ThreadMessageMetadata | null;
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
  /** The computer that runs this thread. */
  host_name?: string;
  title: string;
  provider: string;
  model: string;
  effort?: string;
  created_at: string;
  updated_at: string;
  messages: DaemonThreadMessage[];
  message_count?: number | null;
  clear_events?: DaemonThreadClearEvent[];
  /** `"main"` marks the permanent Main Console thread. */
  role?: string;
  pinned?: boolean;
  starred?: boolean;
  archived?: boolean;
}

export type ThreadPatch = Partial<Pick<DaemonThreadRecord, "title" | "pinned" | "starred" | "archived">> & {
  /** Reasoning level saved with the thread. Null restores the default. */
  effort?: string | null;
};
export type ThreadChange = { type: "update"; patch: ThreadPatch } | { type: "delete" };
export type ThreadPresentation = Required<Pick<DaemonThreadRecord, "id" | "title" | "pinned" | "starred" | "archived">>
  & Pick<DaemonThreadRecord, "effort">;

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
  metadata?: ThreadMessageMetadata;
}

export interface AppendThreadMessageResponse {
  message: DaemonThreadMessage;
  thread: DaemonThreadRecord;
}

export type DelegateState = "starting" | "working" | "completed" | "failed" | "cancelled" | "blocked" | "no_change" | "continued";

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
  host_name?: string;
  state: DelegateState;
  summary?: string | null;
  /** Set on list rows whose summary was shortened. The detail read has all of it. */
  summary_truncated?: boolean;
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

export async function listDaemonThreads(): Promise<(DaemonThreadRecord | ThreadChildLink)[]> {
  const rows = shouldUseBrowserDaemonTransport(isLiveTauri())
    ? await browserListThreads()
    : await invoke<DaemonThreadRecord[]>("daemon_list_threads");
  return rows.map(row => {
    if (typeof row?.id === "string") {
      if (isValidResourceId(row.id)) return row;
      const link = parseChildLink(row, isValidResourceId);
      if (link) return link;
    }
    throw { code: "malformed_response", next_action: "check_status", message: "Malformed thread list entry." };
  });
}

/** Fetch one metadata page. A failed summary request must never trigger a full transcript list. */
export async function listDaemonThreadSummaries(cursor?: string): Promise<DaemonThreadSummaryPage> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserListThreadSummaries(cursor);
  }
  checkSummaryCursor(cursor);
  const raw = await invoke<unknown>("daemon_list_thread_summaries", { cursor: cursor ?? null });
  return parseSummaryPage(raw, cursor, isValidResourceId);
}

export function createDaemonThread(payload: CreateThreadRequest): Promise<DaemonThreadRecord> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserCreateThread(payload);
  }
  return invoke<DaemonThreadRecord>("daemon_create_thread", { payload });
}

export async function changeDaemonThread(id: string, change: ThreadChange): Promise<ThreadPresentation | null> {
  if (isChildLinkId(id)) return readOnlyChild();
  const result: unknown = shouldUseBrowserDaemonTransport(isLiveTauri())
    ? await browserChangeThread(id, change)
    : await invoke("daemon_change_thread", { id, change });
  if (change.type === "delete" && isObj(result) && result.ok === true) return null;
  if (change.type === "update" && isObj(result) && result.id === id && typeof result.title === "string"
    && typeof result.pinned === "boolean" && typeof result.starred === "boolean" && typeof result.archived === "boolean") {
    const effort = typeof result.effort === "string" ? result.effort : undefined;
    // An older daemon ignores the field. Never show its choice as saved.
    if (change.patch.effort === undefined || (change.patch.effort ?? undefined) === effort) {
      return { id, title: result.title, pinned: result.pinned, starred: result.starred, archived: result.archived,
        // An explicit undefined clears the cached level. A reply may omit a cleared one.
        ...(("effort" in result || change.patch.effort !== undefined) && { effort }) };
    }
  }
  throw new Error("The daemon returned an invalid thread update.");
}

function readOnlyChild(): Promise<never> {
  return Promise.reject({ code: "invalid_input", next_action: "check_status", message: "Child links are read-only." });
}

export function getDaemonThread(id: string): Promise<DaemonThreadRecord> {
  if (isChildLinkId(id)) return readOnlyChild();
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetThread(id);
  }
  return invoke<DaemonThreadRecord>("daemon_get_thread", { id });
}

export function getDaemonThreadPage(id: string, cursor: string | null = null): Promise<DaemonThreadPage> {
  if (isChildLinkId(id)) return readOnlyChild();
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserGetThreadPage(id, cursor);
  }
  return invoke<DaemonThreadPage>("daemon_get_thread_page", { id, cursor });
}

/** With a local transcript, request only the durable acknowledgement. Never send local history. */
export async function appendDaemonThreadMessage(
  id: string,
  payload: AppendThreadMessageRequest,
  current?: DaemonThreadRecord,
): Promise<AppendThreadMessageResponse> {
  if (isChildLinkId(id)) return readOnlyChild();
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserAppendThreadMessage(id, payload, current);
  }
  const args = { id, payload: appendRequest(id, payload, current) };
  if (!current) return invoke<AppendThreadMessageResponse>("daemon_append_thread_message", args);
  const raw = await invoke<unknown>("daemon_append_thread_message", args);
  return checkedAppendResponse(raw, id, payload, current);
}

export function listDaemonDelegates(): Promise<DaemonDelegateRun[]> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) {
    return browserListDelegates();
  }
  return invoke<DaemonDelegateRun[]>("daemon_list_delegates");
}

export function createDaemonDelegate(payload: CreateDelegateRequest): Promise<CreateDelegateResponse> {
  if (isChildLinkId(payload.parent_thread_id)) return readOnlyChild();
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
  if (isChildLinkId(id)) return readOnlyChild();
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

export async function uploadDaemonAttachment(dataUrl: string, name?: string): Promise<UploadedAttachment> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) return browserUploadAttachment(dataUrl, name);
  return uploadReceipt(await invoke("daemon_upload_attachment", { dataUrl, name: name ?? null }));
}

export async function readDaemonImage(source: DaemonImageSource): Promise<string> {
  if (shouldUseBrowserDaemonTransport(isLiveTauri())) return browserReadImage(source);
  const { kind, value } = checkedImageSource(source);
  return imageDataUrl(await invoke("daemon_read_image", { kind, value }));
}

export function transcribeDaemonAudio(dataUrl: string): Promise<string> {
  return browserTranscribeAudio(dataUrl);
}
