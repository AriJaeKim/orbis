import { invoke } from "@tauri-apps/api/core";
import { isLiveTauri } from "../../api";
import { browserDaemonFetchJson, shouldUseBrowserDaemonTransport } from "../../browserDaemonTransport";
import { listDaemonDelegates, listDaemonThreadSummaries } from "../../daemonThreads";
import { isObj } from "../../daemonValues";
import { V1_CLIENT, V1_ROUTES } from "../../generated/v1-client";
import type {
  AckMessageResponse,
  MessageEnvelope,
  PollMessagesResponse,
  SendMessageRequest,
  SendMessageResponse,
} from "../../generated/v1-mailbox";
import type { T3ThreadsResponse } from "../../generated/v1-threads";
import type { ThreadProfileResponse } from "../../generated/v1-work";
import { defaultLifecycleClient } from "../context-lifecycle/lifecycleClient";

export type SendMailboxOutcome =
  | {
      refused: true;
      status: 409;
      error: { code: string; message?: string | null };
      receipt: MessageEnvelope;
    }
  | {
      refused: false;
      status: number;
      data: SendMessageResponse;
    };

export interface MailboxDirectorySources {
  threadsRes: { threads?: unknown[]; has_more?: boolean; next_cursor?: string | null } | null;
  t3Res: T3ThreadsResponse | null;
  delegatesRes: { delegates?: unknown[]; items?: unknown[]; has_more?: boolean; next_cursor?: string | null } | null;
  senderProfile: ThreadProfileResponse | null;
}

export interface MailboxClient {
  listMessages: (params: {
    to?: string;
    since?: number;
    limit?: number;
    include_refused?: boolean;
  }) => Promise<PollMessagesResponse>;
  sendMessage: (payload: SendMessageRequest) => Promise<SendMailboxOutcome>;
  ackMessage: (id: string) => Promise<AckMessageResponse>;
  listT3Threads: (offset?: number) => Promise<T3ThreadsResponse>;
  loadDirectorySources: () => Promise<MailboxDirectorySources>;
  getThreadProfile: (threadKey: string) => Promise<ThreadProfileResponse>;
}

const useBrowser = () => shouldUseBrowserDaemonTransport(isLiveTauri());

async function browserSendMessage(payload: SendMessageRequest): Promise<SendMailboxOutcome> {
  const res = await fetch(V1_ROUTES.postMessages, {
    method: "POST",
    credentials: "same-origin",
    cache: "no-store",
    redirect: "error",
    headers: { "Content-Type": "application/json", Accept: "application/json" },
    body: JSON.stringify(payload),
  });
  const data = await res.json().catch(() => null);
  if (res.status === 409 && isObj(data) && isObj(data.error) && data.error.code === "claude_ml_context_excluded") {
    return {
      refused: true,
      status: 409,
      error: { code: String(data.error.code) },
      receipt: data.receipt as MessageEnvelope,
    };
  }
  if (!res.ok || !isObj(data) || data.error) {
    const code = isObj(data) && isObj(data.error) && typeof data.error.code === "string"
      ? data.error.code
      : undefined;
    const msg = isObj(data) && isObj(data.error) && typeof data.error.message === "string"
      ? data.error.message
      : code || `HTTP ${res.status}`;
    throw { code: "http_error", daemon_code: code, http_status: res.status, next_action: "check_status", message: msg };
  }
  return { refused: false, status: res.status, data: data as unknown as SendMessageResponse };
}

export const defaultMailboxClient: MailboxClient = {
  async listMessages(params) {
    if (useBrowser()) {
      return V1_CLIENT.getMessages(
        (method: "GET", path: string) => browserDaemonFetchJson({ method, path, requireSchemaVersion: true }),
        params,
      ) as unknown as Promise<PollMessagesResponse>;
    }
    return invoke<PollMessagesResponse>("daemon_list_messages", {
      to: params.to ?? null,
      since: params.since ?? null,
      limit: params.limit ?? null,
      includeRefused: params.include_refused ?? null,
    });
  },

  async sendMessage(payload) {
    if (useBrowser()) {
      return browserSendMessage(payload);
    }
    const raw = await invoke<Record<string, unknown>>("daemon_send_message", { payload });
    if (raw.refused === true) {
      return {
        refused: true,
        status: 409,
        error: isObj(raw.error) && typeof raw.error.code === "string"
          ? { code: raw.error.code }
          : { code: "claude_ml_context_excluded" },
        receipt: raw.receipt as MessageEnvelope,
      };
    }
    return {
      refused: false,
      status: typeof raw.status === "number" ? raw.status : 201,
      data: raw as unknown as SendMessageResponse,
    };
  },

  async ackMessage(id) {
    if (useBrowser()) {
      return V1_CLIENT.postMessagesIdAck(
        (method, path) => browserDaemonFetchJson({ method, path, body: {}, requireSchemaVersion: true }),
        id,
      ) as unknown as Promise<AckMessageResponse>;
    }
    return invoke<AckMessageResponse>("daemon_ack_message", { id });
  },

  async listT3Threads(offset) {
    if (useBrowser()) {
      return V1_CLIENT.getIntegrationsT3Threads(
        (method: "GET", path: string) => browserDaemonFetchJson({ method, path, requireSchemaVersion: false }),
        offset === undefined ? undefined : { offset },
      ) as unknown as Promise<T3ThreadsResponse>;
    }
    return invoke<T3ThreadsResponse>("daemon_list_t3_threads", { offset: offset ?? null });
  },

  async loadDirectorySources() {
    const [threadsPage, t3Res, delegates, senderProfile] = await Promise.all([
      listDaemonThreadSummaries()
        .then((page) => ({ threads: page.threads, has_more: page.has_more, next_cursor: page.next_cursor }))
        .catch(() => null),
      defaultMailboxClient.listT3Threads().catch(() => null),
      listDaemonDelegates()
        .then((rows) => ({ delegates: rows }))
        .catch(() => null),
      defaultLifecycleClient.getProfile("orbis:main-console").catch(() => null),
    ]);
    return { threadsRes: threadsPage, t3Res, delegatesRes: delegates, senderProfile };
  },

  async getThreadProfile(threadKey) {
    return defaultLifecycleClient.getProfile(threadKey);
  },
};
