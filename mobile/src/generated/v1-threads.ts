// GENERATED — DO NOT EDIT
// Source: docs/openapi.v1.json via tools/generate_v1_clients.py
import type { ThreadMessage, ThreadRecord } from "./v1-work";
export type BookmarkPaths = {
  custom_markdown_path?: string | null;
  json_path: string;
  markdown_path: string;
};
export type BookmarkRestoreBundle = {
  bookmark: ThreadBookmark;
  content_sha256: string;
  generation: number;
  last_restore_sha?: string | null;
  markdown_sha256: string;
  paths: BookmarkPaths;
  restore_prompt: string;
  restored_at?: string | null;
  schema_version: number;
  thread_key: string;
};
export type BookmarkRestoreState = {
  generation: number;
  last_bookmark?: string | null;
  last_bookmark_sha?: string | null;
  last_clear?: string | null;
  last_clear_blocked_reason?: string | null;
  last_restore?: string | null;
  last_restore_sha?: string | null;
  needs_restore: boolean;
  restored_bookmark_sha?: string | null;
};
export type BookmarkSaveSource = "manual" | "external_hook";
export type BookmarkSource = "manual" | "auto_compact" | "auto_clear" | "pre_failover" | "external_hook";
export type ClearThreadBody = {
  expected_last_message_id: string;
  handoff_summary: string;
};
export type T3Accepted = {
  accepted: true;
  delivered_mode?: "steered" | "queued" | "started";
  delivery?: "accepted" | "steered" | "queued" | "started";
  message_id?: string | null;
  run_id?: string | null;
  source: "t3";
  status?: string | null;
  thread_id?: string | null;
};
export type T3Attachment = {
  id: string;
  mime_type: string | null;
  name: string | null;
  size_bytes: number | null;
  type: "image";
  url: string;
};
export type T3CreateRequest = {
  message: string;
  project_id: string;
} | {
  project_id: string;
  thread_id: string;
};
export type T3DetachedSummary = {
  archived?: boolean | null;
  detached: true;
  host_name?: string | null;
  id: string;
  pinned?: boolean | null;
  project_id?: string | null;
  source: "t3";
  starred?: boolean | null;
  status: "detached";
  title: string;
};
export type T3Message = {
  attachments: Array<T3Attachment>;
  content: string;
  content_revision: string;
  created_at: T3Timestamp;
  image_refs?: Array<string>;
  message_id: string;
  role: string;
  streaming: boolean;
  thread_id: string;
  total_chars: number;
  truncated: boolean;
};
export type T3Output = {
  attachments?: Array<T3Attachment>;
  created_at_ms: number;
  image_refs?: Array<string>;
  message_id: string;
  preview: string;
  thread_id: string;
  thread_title: string;
  total_chars: number;
  truncated: boolean;
};
export type T3OutputsResponse = {
  next_cursor: string | null;
  outputs: Array<T3Output>;
};
export type T3RecentOutput = {
  attachments?: Array<T3Attachment>;
  created_at: T3Timestamp;
  id: string;
  image_refs?: Array<string>;
  streaming: number;
  text: string;
};
export type T3SendRequest = {
  client_request_id?: string;
  message: string;
  mode?: "auto" | "queue" | "steer";
  retry_only?: boolean;
  upload_ids?: Array<string>;
};
export type T3Subagent = {
  child_thread_id: string | null;
  completed_at: T3Timestamp | null;
  id: string;
  model: string | null;
  started_at: string | null;
  status: string;
  title: string | null;
  updated_at: T3Timestamp;
};
export type T3ThreadResponse = {
  detached?: true;
  host_name?: string | null;
  id: string;
  messages: Array<T3Message>;
  next_before_id: string | null;
  next_before_seq: number | null;
  next_before_trace_id: string | null;
  next_since_position?: string | null;
  parent_thread_id?: string | null;
  snapshot_status?: "degraded";
  source: "t3";
  subagents: Array<T3Subagent>;
  subagents_total: number;
  subagents_truncated: boolean;
  subthread_running?: number | null;
  subthread_total?: number | null;
  subthreads_has_more?: boolean | null;
  subthreads_next_cursor?: string | null;
  traces: Array<T3Trace>;
};
export type T3ThreadSummary = {
  archived?: boolean | null;
  host_name?: string | null;
  id: string;
  model: string | null;
  parent_thread_id?: string | null;
  pinned?: boolean | null;
  preview: string | null;
  project: string | null;
  project_id: string | null;
  provider?: string | null;
  recent_outputs: Array<T3RecentOutput>;
  source: "t3";
  starred?: boolean | null;
  status: string;
  subagents_count: number;
  title: string;
  updated_at: T3Timestamp;
};
export type T3ThreadsResponse = {
  detached?: true;
  next_offset: number | null;
  threads: Array<T3ThreadSummary | T3DetachedSummary>;
};
export type T3Timestamp = number | string;
export type T3Trace = {
  child_thread_id?: string | null;
  elapsed_ms?: number | null;
  exit_code?: number | null;
  id: string;
  model?: string | null;
  output?: string | null;
  provider?: string | null;
  seq: number;
  status: string | null;
  stderr?: string | null;
  summary: string | null;
  title?: string | null;
  type: string;
  updated_at: T3Timestamp;
};
export type ThreadAppendRequest = {
  content: string;
  finish_reason?: string | null;
  id?: string | null;
  partial?: boolean;
  response_view?: "full" | "receipt";
  role: string;
} | {
  content: string;
  finish_reason?: string | null;
  id?: string | null;
  metadata: ThreadAssistantTrace;
  partial?: boolean;
  response_view: "receipt";
  role: "assistant";
} | {
  content: string;
  partial?: false;
  response_view?: "full" | "receipt";
  role: "assistant";
  tool_result: ThreadToolResult;
};
export type ThreadAppendResponse = {
  message: ThreadMessage;
  schema_version: number;
  thread: ThreadRecord;
} | {
  message: ThreadMessage;
  receipt: ThreadReceipt;
  schema_version: number;
};
export type ThreadAssistantTrace = {
  rag_context_preview?: string | null;
  rag_trace: unknown;
};
export type ThreadBookmark = {
  active_goals?: Array<string>;
  content_sha256: string;
  generation: number;
  key_decisions?: Array<string>;
  message_id?: string | null;
  next_step?: string | null;
  open_files?: Array<string>;
  pending_tasks?: Array<string>;
  revision: number;
  saved_at: string;
  schema_version: number;
  source: BookmarkSource;
  summary: string;
  thread_key: string;
};
export type ThreadBookmarkResponse = {
  bookmark?: ThreadBookmark | null;
  content_sha256?: string | null;
  markdown_path?: string | null;
  markdown_preview?: string | null;
  markdown_sha256?: string | null;
  paths?: BookmarkPaths | null;
  restore_state: BookmarkRestoreState;
  schema_version: number;
  thread_key: string;
};
export type ThreadBookmarkRestoreRequest = {
  expected_sha256?: string | null;
};
export type ThreadBookmarkSaveRequest = {
  active_goals?: Array<string>;
  key_decisions?: Array<string>;
  message_id?: string | null;
  next_step?: string | null;
  open_files?: Array<string>;
  pending_tasks?: Array<string>;
  source?: BookmarkSaveSource | null;
  summary: string;
};
export type ThreadBookmarkSaveResponse = {
  bookmark: ThreadBookmark;
  content_sha256: string;
  markdown_preview: string;
  markdown_sha256: string;
  paths: BookmarkPaths;
  schema_version: number;
  thread_key: string;
};
export type ThreadClearResponse = {
  schema_version: number;
  thread: ThreadRecord;
};
export type ThreadInterruptRequest = {
  expected_prompt_id?: string;
};
export type ThreadInterruptResponse = {
  interrupt_requested: true;
  thread_id: string;
};
export type ThreadListChild = {
  delegate_id?: string | null;
  host_name?: string | null;
  id: string;
  model: string | null;
  parent_thread_id: string;
  provider: string | null;
  source: "t3" | "delegate";
  status?: string | null;
  title: string;
  updated_at: T3Timestamp;
};
export type ThreadListResponse = {
  schema_version: number;
  threads: Array<ThreadRecord | ThreadListChild>;
} | {
  has_more: boolean;
  next_cursor: string | null;
  schema_version: number;
  threads: Array<ThreadSummary | ThreadListChild>;
  total: number;
};
export type ThreadOutputMessage = {
  content: string;
  role: string;
  timestamp?: string;
};
export type ThreadOutputResponse = {
  messages: Array<ThreadOutputMessage>;
  ok: true;
  thread_id: string;
};
export type ThreadReceipt = {
  message_count: number;
  thread_id: string;
  updated_at: string;
};
export type ThreadSummary = {
  archived: boolean;
  created_at: string;
  effort?: string | null;
  host_name?: string | null;
  id: string;
  message_count: number | null;
  model: string;
  permission_ceiling?: string | null;
  permission_ceiling_user_selected?: boolean | null;
  pinned: boolean;
  project_id: string | null;
  provider: string;
  role: string | null;
  settled: boolean;
  starred: boolean;
  subthread_running?: number | null;
  subthread_total?: number | null;
  title: string;
  updated_at: string;
};
export type ThreadToolResult = {
  exit_status?: number | null;
  project_id: string;
  stderr?: string | null;
  tool: string;
  tool_call_id?: string | null;
  verdict?: string | null;
};

export type V1Queries = {
  getAnalyticsDigestWeekly: { end_day?: number; };
  getAnalyticsExport: { window?: "7d" | "30d" | "90d"; repo?: string; group_by?: "none" | "repo" | "model" | "task_class" | "wave"; format?: "json" | "csv"; gzip?: boolean; };
  getAnalyticsFleetScorecard: { window?: "7d" | "30d" | "90d"; repo?: string; group_by?: "none" | "repo" | "model" | "task_class" | "wave"; };
  getIntegrationsT3Outputs: { limit?: number; cursor?: string; };
  getIntegrationsT3Threads: { offset?: number; limit?: number; view?: "full" | "summary"; };
  getIntegrationsT3ThreadsId: {
    limit?: number;
    tail?: number;
    before?: string;
    since_position?: string;
    view?: "full" | "summary";
    max_chars?: number;
    max_bytes?: number;
    before_id?: string;
    before_seq?: number;
    before_trace_id?: string;
    subthreads_limit?: number;
    subthreads_cursor?: string;
  };
  getMessages: { to?: string; since?: number; limit?: number; include_refused?: boolean; };
  getMessagesDeliveries: { state?: string; target?: string; limit?: number; before?: number; };
  getPeers: { view?: "readiness"; };
  deleteSchedulesIdNotepad: { key?: string; all?: boolean; };
  getThreads: { view?: "full" | "summary"; include_children?: "1"; project?: string; archived?: boolean; limit?: number; cursor?: string; };
  getThreadsId: { max_bytes?: number; cursor?: string; full?: 1; preview?: 1; include_delegates?: 0; subthreads_limit?: number; subthreads_cursor?: string; };
};

export function withQuery(path: string, query?: Record<string, string | number | boolean | undefined>) {
  const pairs = Object.entries(query ?? {}).filter(([, value]) => value !== undefined);
  if (!pairs.length) return path;
  return path + "?" + pairs.map(([key, value]) => encodeURIComponent(key) + "=" + encodeURIComponent(String(value))).join("&");
}
function threadOutputPath(path: string, id: string) {
  if (typeof id !== "string" || !id || id.length > 128 || id === "." || id.includes("..") || /[^a-zA-Z0-9:_.-]/.test(id))
    throw new Error("Invalid thread output identifier");
  return withQuery(path, { id });
}
function t3Id(id: string, message = false) {
  const valid = message ? /^[a-zA-Z0-9](?:[a-zA-Z0-9:_.-]|%[0-9a-fA-F]{2})*$/ : /^[a-zA-Z0-9](?:[a-zA-Z0-9:_.-]|%3A)*$/;
  if (!id || id.length > (message ? 1024 : 256) || id.includes("..") || !valid.test(id)) throw new Error("Invalid T3 identifier");
  return encodeURIComponent(id);
}
function threadKey(id: string) {
  if (id?.startsWith("t3:") && (!id.includes("%") || id.startsWith("t3:thread:delegated-task:"))) return "t3%3A" + t3Id(id.slice(3));
  if (!id || !/^(?:orbis:)?[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(id)) throw new Error("Invalid thread key");
  return encodeURIComponent(id);
}

type Request<M, P, T> = (method: M, path: P) => Promise<T>;
export function threadClient(V1_ROUTES: typeof import("./v1-client").V1_ROUTES, bind: (path: string, id: string) => string) {
  return {
    async getIntegrationsT3Outputs<T>(...args: [request: Request<"GET", typeof V1_ROUTES.getIntegrationsT3Outputs, T>] |
      [request: Request<"GET", string, T>, query: V1Queries["getIntegrationsT3Outputs"] | undefined]) {
      if (args.length === 1) return args[0]("GET", V1_ROUTES.getIntegrationsT3Outputs);
      return args[0]("GET", withQuery(V1_ROUTES.getIntegrationsT3Outputs, args[1])); },
    async getIntegrationsT3Threads<T>(...args: [request: Request<"GET", typeof V1_ROUTES.getIntegrationsT3Threads, T>] |
      [request: Request<"GET", string, T>, query: V1Queries["getIntegrationsT3Threads"] | undefined]) {
      if (args.length === 1) return args[0]("GET", V1_ROUTES.getIntegrationsT3Threads);
      return args[0]("GET", withQuery(V1_ROUTES.getIntegrationsT3Threads, args[1])); },
    async postIntegrationsT3Threads<T>(request: Request<"POST", typeof V1_ROUTES.postIntegrationsT3Threads, T>) {
      return request("POST", V1_ROUTES.postIntegrationsT3Threads); },
    async getIntegrationsT3ThreadsId<T>(request: Request<"GET", string, T>, id: string, query?: V1Queries["getIntegrationsT3ThreadsId"]) {
      return request("GET", withQuery(V1_ROUTES.getIntegrationsT3ThreadsId.replace("{id}", t3Id(id)), query)); },
    async getIntegrationsT3ThreadsIdMessagesMessageId<T>(request: Request<"GET", string, T>, id: string, messageId: string) {
      return request("GET", V1_ROUTES.getIntegrationsT3ThreadsIdMessagesMessageId.replace("{id}", t3Id(id)).replace("{message_id}", t3Id(messageId, true))); },
    async postIntegrationsT3ThreadsIdSend<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", V1_ROUTES.postIntegrationsT3ThreadsIdSend.replace("{id}", t3Id(id))); },
    async getMediaLocal<T>(request: Request<"GET", string, T>, path: string, download?: 1) {
      if (!path) throw new Error("Missing media path");
      return request("GET", withQuery(V1_ROUTES.getMediaLocal, { path, download })); },
    async getMediaProbe<T>(request: Request<"GET", string, T>, path: string) {
      if (!path) throw new Error("Missing media path");
      return request("GET", withQuery(V1_ROUTES.getMediaProbe, { path })); },
    async getMessages<T>(...args: [request: Request<"GET", typeof V1_ROUTES.getMessages, T>] |
      [request: Request<"GET", string, T>, query: V1Queries["getMessages"] | undefined]) {
      if (args.length === 1) return args[0]("GET", V1_ROUTES.getMessages);
      return args[0]("GET", withQuery(V1_ROUTES.getMessages, args[1])); },
    async postMessages<T>(request: Request<"POST", typeof V1_ROUTES.postMessages, T>) {
      return request("POST", V1_ROUTES.postMessages); },
    async getMessagesDeadTargets<T>(request: Request<"GET", typeof V1_ROUTES.getMessagesDeadTargets, T>) {
      return request("GET", V1_ROUTES.getMessagesDeadTargets); },
    async postMessagesDeadTargetsClear<T>(request: Request<"POST", typeof V1_ROUTES.postMessagesDeadTargetsClear, T>) {
      return request("POST", V1_ROUTES.postMessagesDeadTargetsClear); },
    async getMessagesDeliveries<T>(...args: [request: Request<"GET", typeof V1_ROUTES.getMessagesDeliveries, T>] |
      [request: Request<"GET", string, T>, query: V1Queries["getMessagesDeliveries"] | undefined]) {
      if (args.length === 1) return args[0]("GET", V1_ROUTES.getMessagesDeliveries);
      return args[0]("GET", withQuery(V1_ROUTES.getMessagesDeliveries, args[1])); },
    async postMessagesDeliveriesIdDiscard<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postMessagesDeliveriesIdDiscard, id)); },
    async postMessagesDeliveriesIdReplay<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postMessagesDeliveriesIdReplay, id)); },
    async getMessagesLoopGuard<T>(request: Request<"GET", typeof V1_ROUTES.getMessagesLoopGuard, T>) {
      return request("GET", V1_ROUTES.getMessagesLoopGuard); },
    async putMessagesLoopGuard<T>(request: Request<"PUT", typeof V1_ROUTES.putMessagesLoopGuard, T>) {
      return request("PUT", V1_ROUTES.putMessagesLoopGuard); },
    async postMessagesIdAck<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postMessagesIdAck, id)); },
    async getPackRemovals<T>(request: Request<"GET", typeof V1_ROUTES.getPackRemovals, T>) {
      return request("GET", V1_ROUTES.getPackRemovals); },
    async postPackRemovals<T>(request: Request<"POST", typeof V1_ROUTES.postPackRemovals, T>) {
      return request("POST", V1_ROUTES.postPackRemovals); },
    async deletePackRemovalsId<T>(request: Request<"DELETE", string, T>, id: string) {
      return request("DELETE", bind(V1_ROUTES.deletePackRemovalsId, id)); },
    async putPacksIdWaivers<T>(request: Request<"PUT", string, T>, id: string) {
      return request("PUT", bind(V1_ROUTES.putPacksIdWaivers, id)); },
    async getPeers<T>(...args: [request: Request<"GET", typeof V1_ROUTES.getPeers, T>] |
      [request: Request<"GET", string, T>, query: V1Queries["getPeers"] | undefined]) {
      if (args.length === 1) return args[0]("GET", V1_ROUTES.getPeers);
      return args[0]("GET", withQuery(V1_ROUTES.getPeers, args[1])); },
    async getThreadOutput<T>(request: Request<"GET", string, T>, id: string) {
      return request("GET", threadOutputPath(V1_ROUTES.getThreadOutput, id)); },
    async getThreads<T>(...args: [request: Request<"GET", typeof V1_ROUTES.getThreads, T>] |
      [request: Request<"GET", string, T>, query: V1Queries["getThreads"] | undefined]) {
      if (args.length === 1) return args[0]("GET", V1_ROUTES.getThreads);
      return args[0]("GET", withQuery(V1_ROUTES.getThreads, args[1])); },
    async postThreads<T>(request: Request<"POST", typeof V1_ROUTES.postThreads, T>) {
      return request("POST", V1_ROUTES.postThreads); },
    async deleteThreadsId<T>(request: Request<"DELETE", string, T>, id: string) {
      return request("DELETE", bind(V1_ROUTES.deleteThreadsId, id)); },
    async getThreadsId<T>(request: Request<"GET", string, T>, id: string, query?: V1Queries["getThreadsId"]) {
      return request("GET", withQuery(bind(V1_ROUTES.getThreadsId, id), query)); },
    async patchThreadsId<T>(request: Request<"PATCH", string, T>, id: string) {
      return request("PATCH", bind(V1_ROUTES.patchThreadsId, id)); },
    async getThreadsIdBookmark<T>(request: Request<"GET", string, T>, id: string) {
      return request("GET", V1_ROUTES.getThreadsIdBookmark.replace("{id}", threadKey(id))); },
    async postThreadsIdBookmark<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", V1_ROUTES.postThreadsIdBookmark.replace("{id}", threadKey(id))); },
    async postThreadsIdClear<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postThreadsIdClear, id)); },
    async postThreadsIdContext<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", V1_ROUTES.postThreadsIdContext.replace("{id}", threadKey(id))); },
    async getThreadsIdHealth<T>(request: Request<"GET", string, T>, id: string) {
      return request("GET", V1_ROUTES.getThreadsIdHealth.replace("{id}", threadKey(id))); },
    async postThreadsIdInterrupt<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postThreadsIdInterrupt, id)); },
    async postThreadsIdLifecycleEvaluate<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", V1_ROUTES.postThreadsIdLifecycleEvaluate.replace("{id}", threadKey(id))); },
    async postThreadsIdMessages<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", bind(V1_ROUTES.postThreadsIdMessages, id)); },
    async getThreadsIdProfile<T>(request: Request<"GET", string, T>, id: string) {
      return request("GET", V1_ROUTES.getThreadsIdProfile.replace("{id}", threadKey(id))); },
    async patchThreadsIdProfile<T>(request: Request<"PATCH", string, T>, id: string) {
      return request("PATCH", V1_ROUTES.patchThreadsIdProfile.replace("{id}", threadKey(id))); },
    async postThreadsIdRestore<T>(request: Request<"POST", string, T>, id: string) {
      return request("POST", V1_ROUTES.postThreadsIdRestore.replace("{id}", threadKey(id))); },
    async getWorkspaceFile<T>(request: Request<"GET", string, T>, path: string, root?: string) {
      if (!path) throw new Error("Missing workspace path");
      return request("GET", withQuery(V1_ROUTES.getWorkspaceFile, { path, root })); },
  };
}
