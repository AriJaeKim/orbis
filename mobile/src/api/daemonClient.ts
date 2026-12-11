import { type Connection, validateConnection } from './connection';
import {
  InvalidDaemonResponse, parseBalance, parseGrants, parsePrompt, parseResources, parseStatus,
  parseThread, parseThreads,
} from './contracts';

export const DAEMON_REQUEST_TIMEOUT_MS = 12_000;
const DAEMON_PROMPT_TIMEOUT_MS = 180_000;
const THREAD_LIST_LIMIT = 30;
const THREAD_TAIL_BYTES = 768 * 1024;

export type DaemonFetch = (url: string, init: {
  method: string;
  headers: Record<string, string>;
  body?: string;
  signal: AbortSignal;
  redirect: 'error';
  credentials: 'omit';
}) => Promise<{ status: number; ok: boolean; json(): Promise<unknown> }>;

export class DaemonError extends Error {
  constructor(message: string, readonly status?: number) { super(message); }
}

export function createDaemonClient(connection: Connection, transport: DaemonFetch,
  requestTimeoutMs = DAEMON_REQUEST_TIMEOUT_MS) {
  const { serverUrl, token } = validateConnection(connection);

  async function request<T>(path: string, parse: (data: unknown) => T,
    options: { method?: 'POST' | 'PUT'; body?: object; timeoutMs?: number } = {}): Promise<T> {
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        reject(new DaemonError('The daemon took too long to respond.'));
        controller.abort();
      }, options.timeoutMs ?? requestTimeoutMs);
    });
    const perform = async () => {
      const headers: Record<string, string> = { Authorization: 'Bearer ' + token, Accept: 'application/json' };
      const body = options.body === undefined ? undefined : JSON.stringify(options.body);
      if (body !== undefined) headers['Content-Type'] = 'application/json';
      const response = await transport(serverUrl + path, {
        method: options.method ?? 'GET', headers, body,
        signal: controller.signal, redirect: 'error', credentials: 'omit',
      });
      if (!response.ok) {
        const message = response.status === 401 ? 'The daemon rejected the bearer token.'
          : response.status === 503 ? 'This daemon service is temporarily unavailable.'
          : 'The daemon rejected the request (HTTP ' + response.status + ').';
        throw new DaemonError(message, response.status);
      }
      let data: unknown;
      try { data = await response.json(); }
      catch { throw new InvalidDaemonResponse(); }
      return parse(data);
    };
    try {
      return await Promise.race([perform(), timeout]);
    } catch (error) {
      if (error instanceof DaemonError || error instanceof InvalidDaemonResponse) throw error;
      throw new DaemonError('Could not reach the daemon. Check the server address and network.');
    } finally {
      clearTimeout(timer);
    }
  }

  return {
    fetchStatus: () => request('/v1/status', parseStatus),
    fetchThreads: () => request('/v1/threads?archived=false&limit=' + THREAD_LIST_LIMIT, parseThreads),
    fetchThread: (id: string) =>
      request('/v1/threads/' + encodeURIComponent(id) + '?max_bytes=' + THREAD_TAIL_BYTES, parseThread),
    sendPrompt: (threadId: string, prompt: string) => request('/api/orchestrator/chat', parsePrompt, {
      method: 'POST', body: { prompt, thread_id: threadId, record_in_thread: true, clarify: false },
      timeoutMs: DAEMON_PROMPT_TIMEOUT_MS,
    }),
    fetchResources: () => request('/v1/telemetry/resources', parseResources),
    fetchDelegationBalance: () => request('/v1/delegation/balance', parseBalance),
    fetchGrants: () => request('/v1/grants', parseGrants),
    saveGrants: (content: string) => request('/v1/grants', parseGrants, { method: 'PUT', body: { content } }),
  };
}

export type DaemonClient = ReturnType<typeof createDaemonClient>;
