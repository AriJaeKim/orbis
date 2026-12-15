import { type Connection, validateConnection } from './connection';
import {
  InvalidDaemonResponse, parseBacklog, parseBacklogMutation, parseBalance, parseGrants,
  parsePrompt, parseResources, parseScheduleRun, parseSchedules, parseStatus, parseThread,
  parseThreads,
} from './contracts';

export const DAEMON_REQUEST_TIMEOUT_MS = 12_000;
const DAEMON_PROMPT_TIMEOUT_MS = 180_000;
const THREAD_LIST_LIMIT = 30;
const BACKLOG_LIST_LIMIT = 20;
const THREAD_TAIL_BYTES = 768 * 1024;
const MAIN_CONSOLE_THREAD_ID = 'main-console';

function httpErrorMessage(status: number): string {
  if (status === 401) return 'The daemon rejected the bearer token.';
  if (status === 404) return 'The requested daemon item was not found.';
  if (status === 409) return 'This action conflicted with current daemon state.';
  if (status === 429) return 'The daemon queue is full. Wait a moment and try again.';
  if (status === 503) return 'This daemon service is temporarily unavailable.';
  return 'The daemon rejected the request (HTTP ' + status + ').';
}

function promptFailureMessage(code: string | null): string {
  if (code === 'executor_unavailable' || code === 'no_eligible_provider') {
    return 'No prompt executor is currently available on this daemon.';
  }
  if (code === 'thread_prompt_already_running') {
    return 'A prompt is already running in this thread.';
  }
  if (code === 'prompt_interrupted') return 'Prompt was interrupted.';
  return 'The daemon could not complete this prompt.';
}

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
        throw new DaemonError(httpErrorMessage(response.status), response.status);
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
    sendPrompt: async (threadId: string, prompt: string, options: { role?: string | null } = {}) => {
      const useRecord = threadId === MAIN_CONSOLE_THREAD_ID
        || (options.role != null && options.role.length > 0);
      const body = useRecord
        ? { prompt, thread_id: threadId, record_in_thread: true, clarify: false }
        : { prompt, thread_id: threadId, log_in_thread: true, clarify: false };
      const result = await request('/api/orchestrator/chat', parsePrompt, {
        method: 'POST', body, timeoutMs: DAEMON_PROMPT_TIMEOUT_MS,
      });
      if (!result.ok) throw new DaemonError(promptFailureMessage(result.code));
      return result.reply;
    },
    fetchBacklog: (limit = BACKLOG_LIST_LIMIT) =>
      request('/v1/backlog?limit=' + limit, parseBacklog),
    approveBacklogItem: (item: {
      repo: string; title: string; priority?: string | null;
      branch?: string | null; prNumber?: number | null;
    }) => {
      if (item.branch == null && item.prNumber == null) {
        return Promise.reject(new DaemonError(
          'This backlog item has no branch or PR key yet; approve it via the console thread.',
        ));
      }
      const body: Record<string, unknown> = {
        repo: item.repo, title: item.title, status: 'in_progress',
      };
      if (item.priority) body.priority = item.priority;
      if (item.branch != null) body.branch = item.branch;
      if (item.prNumber != null) body.pr_number = item.prNumber;
      return request('/v1/backlog', parseBacklogMutation, { method: 'POST', body });
    },
    closeBacklogItem: (id: string, note: string) => request(
      '/v1/backlog/' + encodeURIComponent(id) + '/close',
      parseBacklogMutation,
      {
        method: 'POST',
        body: {
          status: 'dropped',
          receipt: {
            kind: 'dropped_by_ariel',
            reference: 'mobile-console',
            at: new Date().toISOString(),
            note,
          },
        },
      },
    ),
    fetchSchedules: () => request('/v1/schedules?compact=1', parseSchedules),
    runSchedule: (id: string) => request(
      '/v1/schedules/' + encodeURIComponent(id) + '/run',
      parseScheduleRun,
      { method: 'POST', body: {} },
    ),
    fetchResources: () => request('/v1/telemetry/resources', parseResources),
    fetchDelegationBalance: () => request('/v1/delegation/balance', parseBalance),
    fetchGrants: () => request('/v1/grants', parseGrants),
    saveGrants: (content: string) => request('/v1/grants', parseGrants, { method: 'PUT', body: { content } }),
  };
}

export type DaemonClient = ReturnType<typeof createDaemonClient>;
