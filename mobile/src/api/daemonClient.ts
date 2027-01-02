import { V1_CLIENT, V1_ROUTES } from '../generated/v1-client';
import type { MediaKind } from '../generated/v1-lifecycle';
import { type Connection, validateConnection } from './connection';
import {
  isBlockedPath, isValidWorkspaceRoot, MAX_MEDIA_PATH_LENGTH, mediaBasename, threadImageRoute,
} from './threadImages';
import {
  buildWebThreadUrl, type HtmlPreviewPrepared, MAX_INLINE_HTML_BYTES, type MediaProbeResult,
  normalizeAttachmentPath, normalizeHtmlPath, normalizeProbePath, prepareInlineHtmlCandidate,
  type WorkspaceFileResult,
} from './threadMedia';
import {
  daemonErrorCode, InvalidDaemonResponse, parseBacklog, parseBacklogMutation, parseBalance, parseDeviceKey, parseGrants,
  parsePeers, parsePushResponse, parseRecord,
  isPromptReplay, parsePrompt, parseResources, parseScheduleRun, parseSchedules, parseStatus, parseSteer, parseThreadPage,
  parseThreadListPage, parseThreads, type ThreadSummary,
} from './contracts';

export const DAEMON_REQUEST_TIMEOUT_MS = 12_000;
export const DAEMON_DOWNLOAD_TIMEOUT_MS = 60_000;
const DAEMON_PROMPT_TIMEOUT_MS = 180_000;
const THREAD_LIST_LIMIT = 30;
const MAX_THREAD_LIST_PAGES = 100;
const BACKLOG_LIST_LIMIT = 20;
const THREAD_TAIL_BYTES = 768 * 1024;
export const MAIN_CONSOLE_THREAD_ID = 'main-console';

function httpErrorMessage(status: number): string {
  if (status === 401) return 'The daemon rejected the bearer token.';
  if (status === 404) return 'The requested daemon item was not found.';
  if (status === 409) return 'This action conflicted with current daemon state.';
  if (status === 429) return 'The daemon queue is full. Wait a moment and try again.';
  if (status === 503) return 'This daemon service is temporarily unavailable.';
  return 'The daemon rejected the request (HTTP ' + status + ').';
}

function promptFailureMessage(code: string | null, fallback = 'The daemon could not complete this prompt.'): string {
  if (code === 'prompt_executor_unavailable' || code === 'executor_unavailable' || code === 'no_eligible_provider') {
    return 'No prompt executor is currently available on this daemon.';
  }
  if (code === 'thread_prompt_already_running') {
    return 'A prompt is already running in this thread.';
  }
  if (code === 'prompt_interrupted') return 'Prompt was interrupted.';
  if (code === 'prompt_outcome_unknown') return 'Delivery is uncertain. Check the thread before sending again.';
  return fallback;
}

interface DaemonResponse {
  status: number;
  ok: boolean;
  json(): Promise<unknown>;
  headers?: { get(name: string): string | null };
  arrayBuffer?(): Promise<ArrayBuffer>;
  body?: { getReader(): { read(): Promise<{ done: boolean; value?: Uint8Array }>; cancel(): Promise<void> } } | null;
}

export type DaemonFetch = (url: string, init: {
  method: string;
  headers: Record<string, string>;
  body?: string;
  signal: AbortSignal;
  redirect: 'error';
  credentials: 'omit';
}) => Promise<DaemonResponse>;

const IMAGE_ACCEPT = 'image/png, image/jpeg, image/gif, image/webp';
const MAX_LOCAL_MEDIA_BYTES = 15 * 1024 * 1024;
const MAX_DOWNLOAD_MEDIA_BYTES = 25 * 1024 * 1024;
const MEDIA_KINDS = new Set<MediaKind>(['image', 'svg', 'video', 'audio', 'pdf', 'html', 'document']);

function positiveInt(value: unknown): number | null {
  return typeof value === 'number' && Number.isInteger(value) && value > 0 ? value : null;
}

function parseMediaProbe(value: unknown): MediaProbeResult {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new InvalidDaemonResponse();
  const data = value as Record<string, unknown>;
  if (data.schema_version !== 1 || data.ok !== true
    || typeof data.kind !== 'string' || !MEDIA_KINDS.has(data.kind as MediaKind)
    || typeof data.mime !== 'string' || typeof data.filename !== 'string'
    || typeof data.bytes !== 'number' || !Number.isFinite(data.bytes) || data.bytes < 0
    || typeof data.range_supported !== 'boolean' || typeof data.previewable !== 'boolean') {
    throw new InvalidDaemonResponse();
  }
  return {
    kind: data.kind as MediaKind,
    mime: data.mime,
    bytes: data.bytes,
    filename: data.filename,
    rangeSupported: data.range_supported,
    previewable: data.previewable,
    width: positiveInt(data.width),
    height: positiveInt(data.height),
    durationMs: positiveInt(data.duration_ms),
    pageCount: positiveInt(data.page_count),
    etag: typeof data.etag === 'string' ? data.etag : null,
    refusalReason: typeof data.refusal_reason === 'string' ? data.refusal_reason : null,
  };
}

function parseHtmlPreviewPrepare(value: unknown): HtmlPreviewPrepared {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new InvalidDaemonResponse();
  const data = value as Record<string, unknown>;
  if (data.schema_version !== 1 || data.ok !== true || data.sandbox !== 'allow-scripts'
    || typeof data.srcdoc !== 'string' || !data.srcdoc || typeof data.source !== 'string'
    || typeof data.csp !== 'string' || typeof data.title !== 'string'
    || typeof data.byte_len !== 'number' || !Number.isFinite(data.byte_len) || data.byte_len < 0) {
    throw new InvalidDaemonResponse();
  }
  const warnings = Array.isArray(data.warnings)
    ? data.warnings.filter((w): w is string => typeof w === 'string') : [];
  return {
    title: data.title,
    byteLen: data.byte_len,
    srcdoc: data.srcdoc,
    source: data.source,
    csp: data.csp,
    sandbox: data.sandbox,
    warnings,
  };
}

function parseWorkspaceFile(value: unknown): WorkspaceFileResult {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new InvalidDaemonResponse();
  const data = value as Record<string, unknown>;
  const size = typeof data.size_bytes === 'number' ? data.size_bytes : data.size;
  if (data.schema_version !== 1 || data.ok !== true
    || typeof data.root !== 'string' || typeof data.path !== 'string'
    || typeof size !== 'number' || !Number.isFinite(size) || size < 0
    || typeof data.binary !== 'boolean' || typeof data.truncated !== 'boolean'
    || typeof data.content !== 'string') {
    throw new InvalidDaemonResponse();
  }
  return {
    root: data.root,
    path: data.path,
    size,
    binary: data.binary,
    truncated: data.truncated,
    content: data.content,
    mime: typeof data.mime === 'string' ? data.mime : null,
  };
}

function parseDownloadFilename(disposition: string | null | undefined, fallbackRef: string): string {
  if (disposition) {
    const quoted = /filename="([^"]+)"/i.exec(disposition)?.[1];
    if (quoted && !/[\\/\x00-\x1f]/.test(quoted)) return quoted;
  }
  return mediaBasename(fallbackRef);
}

async function readBoundedBytes(response: DaemonResponse, cap: number, signal: AbortSignal): Promise<Uint8Array> {
  const rawLength = response.headers?.get('Content-Length');
  const declared = rawLength !== null && rawLength !== undefined && rawLength.trim() !== '' ? Number(rawLength) : NaN;
  if (Number.isFinite(declared) && declared > cap) {
    throw new DaemonError('File exceeds the mobile download cap.', 413, 'media_too_large');
  }
  const reader = response.body?.getReader?.();
  if (reader) {
    const chunks: Uint8Array[] = [];
    let total = 0;
    const cancel = () => { void reader.cancel().catch(() => {}); };
    signal.addEventListener('abort', cancel, { once: true });
    try {
      while (true) {
        if (signal.aborted) {
          await reader.cancel().catch(() => {});
          throw new DaemonError('Download cancelled.');
        }
        const { done, value } = await reader.read();
        if (done) break;
        if (!value || !value.byteLength) continue;
        total += value.byteLength;
        if (total > cap) {
          await reader.cancel().catch(() => {});
          throw new DaemonError('File exceeds the mobile download cap.', 413, 'media_too_large');
        }
        chunks.push(value);
      }
    } catch (error) {
      await reader.cancel().catch(() => {});
      if (signal.aborted && !(error instanceof DaemonError)) throw new DaemonError('Download cancelled.');
      throw error;
    } finally {
      signal.removeEventListener('abort', cancel);
    }
    if (signal.aborted) throw new DaemonError('Download cancelled.');
    const combined = new Uint8Array(total);
    let offset = 0;
    for (const chunk of chunks) {
      combined.set(chunk, offset);
      offset += chunk.byteLength;
    }
    return combined;
  }
  if (!response.arrayBuffer) throw new InvalidDaemonResponse();
  const bytes = new Uint8Array(await response.arrayBuffer());
  if (signal.aborted) throw new DaemonError('Download cancelled.');
  if (bytes.length > cap) throw new DaemonError('File exceeds the mobile download cap.', 413, 'media_too_large');
  return bytes;
}

async function imageDataUri(response: DaemonResponse, signal: AbortSignal) {
  const mime = response.headers?.get('Content-Type')?.split(';')[0].trim().toLowerCase();
  if (!mime || !IMAGE_ACCEPT.split(', ').includes(mime) || !response.arrayBuffer
    || Number(response.headers?.get('Content-Length')) > MAX_LOCAL_MEDIA_BYTES) {
    throw new InvalidDaemonResponse();
  }
  const bytes = new Uint8Array(await response.arrayBuffer());
  if (signal.aborted) throw new DaemonError('Image request cancelled.');
  if (!bytes.length || bytes.length > MAX_LOCAL_MEDIA_BYTES) throw new InvalidDaemonResponse();
  // Whole base64 triples keep padding confined to the final chunk.
  const chunkBytes = 3 * 4096;
  let uri = 'data:' + mime + ';base64,';
  for (let i = 0; i < bytes.length; i += chunkBytes) {
    uri += btoa(String.fromCharCode(...bytes.subarray(i, i + chunkBytes)));
  }
  return uri;
}

export class DaemonError extends Error {
  constructor(message: string, readonly status?: number, readonly code: string | null = null) { super(message); }
}

// A parsed negative prompt result is definitive even on an HTTP 2xx replay.
export class PromptRejected extends DaemonError {}

export function createDaemonClient(connection: Connection, transport: DaemonFetch,
  requestTimeoutMs = DAEMON_REQUEST_TIMEOUT_MS, lifetime?: AbortSignal) {
  const { serverUrl, token } = validateConnection(connection);

  type RequestOptions = {
    method?: 'POST' | 'PUT'; body?: object; timeoutMs?: number; signal?: AbortSignal;
    isReplay?: (data: unknown) => boolean;
  };
  async function read<T>(path: string, accept: string, decode: (response: DaemonResponse, signal: AbortSignal) => Promise<T>,
    options: RequestOptions): Promise<T> {
    const controller = new AbortController();
    const abort = () => controller.abort();
    if (lifetime?.aborted || options.signal?.aborted) throw new DaemonError('Request cancelled.');
    lifetime?.addEventListener('abort', abort);
    options.signal?.addEventListener('abort', abort);
    let timer: ReturnType<typeof setTimeout> | undefined;
    const timeout = new Promise<never>((_, reject) => {
      timer = setTimeout(() => {
        reject(new DaemonError('The daemon took too long to respond.'));
        controller.abort();
      }, options.timeoutMs ?? requestTimeoutMs);
    });
    const perform = async () => {
      const headers: Record<string, string> = { Authorization: 'Bearer ' + token, Accept: accept };
      const body = options.body === undefined ? undefined : JSON.stringify(options.body);
      if (body !== undefined) headers['Content-Type'] = 'application/json';
      const response = await transport(serverUrl + path, {
        method: options.method ?? 'GET', headers, body,
        signal: controller.signal, redirect: 'error', credentials: 'omit',
      });
      if (!response.ok) {
        let data: unknown;
        try { data = await response.json(); }
        catch { /* A proxy may return an empty or non-JSON error body. */ }
        const code = daemonErrorCode(data);
        const fallback = httpErrorMessage(response.status);
        if (options.isReplay?.(data)) {
          throw new PromptRejected(promptFailureMessage(code, fallback), response.status, code);
        }
        const message = response.status === 409 || response.status === 503
          ? promptFailureMessage(code, fallback) : fallback;
        throw new DaemonError(message, response.status, code);
      }
      if (controller.signal.aborted) throw new DaemonError('Request cancelled.');
      const result = await decode(response, controller.signal);
      if (controller.signal.aborted) throw new DaemonError('Request cancelled.');
      return result;
    };
    try {
      return await Promise.race([perform(), timeout]);
    } catch (error) {
      if (error instanceof DaemonError || error instanceof InvalidDaemonResponse) throw error;
      throw new DaemonError('Could not reach the daemon. Check the server address and network.');
    } finally {
      clearTimeout(timer);
      lifetime?.removeEventListener('abort', abort);
      options.signal?.removeEventListener('abort', abort);
    }
  }

  function request<T>(path: string, parse: (data: unknown) => T, options: RequestOptions = {}) {
    return read(path, 'application/json', async response => {
      let data: unknown;
      try { data = await response.json(); }
      catch { throw new InvalidDaemonResponse(); }
      if (options.signal?.aborted) throw new DaemonError('Request cancelled.');
      return parse(data);
    }, options);
  }

  async function fetchThreads(signal?: AbortSignal, onPage?: (rows: ThreadSummary[]) => void,
    requireComplete = false) {
    const rows = new Map<string, ThreadSummary>();
    const seen = new Set<string>();
    let total: unknown;
    const readPage = (_method: 'GET', path: string) =>
      request(path, data => parseThreadListPage(data, requireComplete), { signal });
    let cursor: string | undefined;
    let restarted = false;
    for (let index = 0; index < MAX_THREAD_LIST_PAGES; index++) {
      let page;
      try {
        page = await V1_CLIENT.getThreads(readPage, {
          view: 'summary', archived: false, limit: THREAD_LIST_LIMIT, cursor,
        });
      } catch (error) {
        if (!(error instanceof DaemonError) || signal?.aborted) throw error;
        // Older daemons reject the view parameter and have no cursor support.
        if (!requireComplete && index === 0 && (error.status === 400 || error.status === 404)) {
          return request('/v1/threads?archived=false&limit=' + THREAD_LIST_LIMIT, parseThreads, { signal });
        }
        // Cursors are snapshot-bound. Never mix rows across a concurrent change.
        if (!cursor || restarted || error.status !== 409 || error.code !== 'cursor_expired') throw error;
        restarted = true;
        cursor = undefined;
        total = undefined;
        rows.clear();
        seen.clear();
        continue;
      }
      if (signal?.aborted) throw new DaemonError('Request cancelled.');
      if (requireComplete && total !== undefined && page.total !== total) throw new InvalidDaemonResponse();
      total = page.total;
      const before = rows.size;
      for (const thread of page.threads) {
        if (requireComplete && rows.has(thread.id)) throw new InvalidDaemonResponse();
        if (!rows.has(thread.id)) rows.set(thread.id, thread);
      }
      if (!page.nextCursor) {
        if (requireComplete && total !== undefined && total !== rows.size) throw new InvalidDaemonResponse();
        return [...rows.values()];
      }
      if (rows.size > before) onPage?.([...rows.values()]);
      cursor = page.nextCursor;
      if (seen.has(cursor)) break;
      seen.add(cursor);
    }
    throw new DaemonError('Thread list incomplete. Refresh to try again.');
  }

  function fetchThreadPage(id: string, cursor?: string, signal?: AbortSignal) {
    const path = '/v1/threads/' + encodeURIComponent(id) + '?max_bytes=' + THREAD_TAIL_BYTES;
    return request(path + (cursor ? '&cursor=' + encodeURIComponent(cursor) : ''),
      data => parseThreadPage(data, id), { signal });
  }

  return {
    fetchThreadImage: async (reference: string, signal?: AbortSignal) => {
      const path = threadImageRoute(reference);
      if (!path) throw new DaemonError('Invalid image reference.');
      return read(path, IMAGE_ACCEPT, imageDataUri, { signal });
    },
    probeMedia: async (reference: string, signal?: AbortSignal) => {
      const path = normalizeProbePath(reference);
      if (!path) throw new DaemonError('Invalid media path.');
      return V1_CLIENT.getMediaProbe((_, route) => request(route, parseMediaProbe, { signal }), path);
    },
    downloadMedia: async (reference: string, options: { signal?: AbortSignal; maxBytes?: number; timeoutMs?: number } = {}) => {
      const path = normalizeAttachmentPath(reference) ?? normalizeProbePath(reference);
      if (!path) throw new DaemonError('Invalid media path.');
      const cap = options.maxBytes ?? MAX_DOWNLOAD_MEDIA_BYTES;
      return V1_CLIENT.getMediaLocal((_, route) => read(route, '*/*', async (response, signal) => {
        const bytes = await readBoundedBytes(response, cap, signal);
        const mime = response.headers?.get('Content-Type')?.split(';')[0].trim().toLowerCase()
          || 'application/octet-stream';
        const filename = parseDownloadFilename(response.headers?.get('Content-Disposition'), path);
        return { filename, mime, bytes, byteLength: bytes.length };
      }, { signal: options.signal, timeoutMs: options.timeoutMs ?? DAEMON_DOWNLOAD_TIMEOUT_MS }), path, 1);
    },
    prepareHtmlPreview: async (input: { html?: string; path?: string; title?: string }, signal?: AbortSignal) => {
      const hasHtml = typeof input.html === 'string';
      const hasPath = typeof input.path === 'string';
      if (hasHtml === hasPath) throw new DaemonError('Specify either HTML source or a workspace HTML path.');
      const body: { html?: string; path?: string; title?: string } = {};
      if (input.title) body.title = input.title;
      if (hasHtml) {
        const candidate = prepareInlineHtmlCandidate(input.html!);
        const byteLen = new TextEncoder().encode(candidate).length;
        if (byteLen > MAX_INLINE_HTML_BYTES) {
          throw new DaemonError('HTML preview exceeds the size limit.', 413, 'payload_too_large');
        }
        body.html = candidate;
      } else {
        const path = normalizeHtmlPath(input.path!);
        if (!path) throw new DaemonError('Invalid HTML preview path.', 403, 'blocked_path');
        body.path = path;
      }
      return V1_CLIENT.postPreviewHtmlPrepare((method, route) =>
        request(route, parseHtmlPreviewPrepare, { method, body, signal }));
    },
    fetchWorkspaceFile: async (path: string, root?: string, signal?: AbortSignal) => {
      const clean = path.trim();
      const cleanRoot = root === undefined ? undefined : root.trim();
      if (
        !clean || clean.length > MAX_MEDIA_PATH_LENGTH || /[\x00-\x1f\x7f?#]/.test(clean)
        || /%[a-f0-9]{2}/i.test(clean) || clean.replace(/\\/g, '/').split('/').includes('..')
        || isBlockedPath(clean) || (cleanRoot !== undefined && !isValidWorkspaceRoot(cleanRoot))
      ) {
        throw new DaemonError('Invalid workspace file path.', 403, 'blocked_path');
      }
      return V1_CLIENT.getWorkspaceFile(
        (_, route) => request(route, parseWorkspaceFile, { signal }),
        clean,
        cleanRoot,
      );
    },
    webThreadUrl: (threadId?: string) => buildWebThreadUrl(serverUrl, threadId),
    fetchStatus: (signal?: AbortSignal) => V1_CLIENT.getStatus((_, path) => request(path, parseStatus, { signal })),
    fetchPeers: (signal?: AbortSignal) => V1_CLIENT.getPeers((_: 'GET', path: string) => request(path, parsePeers, { signal })),
    fetchRecord: (path: string, signal?: AbortSignal) => request(path, parseRecord, { signal }),
    /** Exchange the pairing token for this phone's own key, which survives daemon restarts. */
    issueDeviceKey: (clientId: string, name: string, signal?: AbortSignal) => V1_CLIENT.postPairingDevice(
      (method, path) => request(path, parseDeviceKey, { method, signal, body: { client_id: clientId, name } })),
    registerPush: (endpoint_url: string, token: string) => V1_CLIENT.postPushRegister(
      (method, path) => request(path, parsePushResponse, { method, body: { device_id: 'self', endpoint_url, token } })),
    unregisterPush: () => V1_CLIENT.postPushUnregister(
      (method, path) => request(path, parsePushResponse, { method, body: { device_id: 'self' } })),
    fetchCompleteThreads: (signal?: AbortSignal) => fetchThreads(signal, undefined, true),
    fetchThreads,
    fetchThreadPage,
    fetchThread: async (id: string) => (await fetchThreadPage(id)).messages,
    steerThread: async (threadId: string, message: string, requestId: string, expectedRequestId?: string) => {
      const result = await request(V1_ROUTES.postPrompt + '/steer', data => parseSteer(data, threadId, requestId), {
        method: 'POST', body: { thread_id: threadId, message, requestId, whenIdle: 'reject', expectedRequestId },
      });
      if (result.status === 'pending') throw new DaemonError('Awaiting confirmation.', 202, 'prompt_pending');
      return result;
    },
    sendPrompt: async (threadId: string, prompt: string,
      options: { role?: string | null; requestId?: string;
        onDelivery?: (mode: import('./contracts').DeliveredMode) => void; uploadIds?: readonly string[] } = {}) => {
      // The daemon resolves history, model and project routing from the stored thread.
      const body = {
        prompt, thread_id: threadId, record_in_thread: true, clarify: false,
        prompt_id: options.requestId, client_request_id: options.requestId,
        attachments: options.uploadIds?.map(upload_id => ({ upload_id })),
      };
      const result = await request(V1_ROUTES.postPrompt, data => parsePrompt(data, options.requestId, threadId), {
        method: 'POST', body, timeoutMs: DAEMON_PROMPT_TIMEOUT_MS,
        isReplay: data => isPromptReplay(data, options.requestId, threadId),
      });
      if (!result.ok && result.code === 'prompt_pending') throw new DaemonError('Awaiting confirmation.', 202, result.code);
      if (!result.ok) throw new PromptRejected(promptFailureMessage(result.code), undefined, result.code);
      if (result.deliveredMode) options.onDelivery?.(result.deliveredMode);
      return result.reply;
    },
    fetchBacklog: (limit = BACKLOG_LIST_LIMIT, signal?: AbortSignal) =>
      request('/v1/backlog?limit=' + limit, parseBacklog, { signal }),
    approveBacklogItem: async (id: string) => {
      const result = await request(V1_ROUTES.postBacklog, parseBacklogMutation, {
        method: 'POST', body: { id, action: 'approve' },
      });
      if (result.id !== id) {
        throw new DaemonError('The daemon updated ' + result.id + ' instead of ' + id
          + '. Refresh the backlog before retrying.');
      }
      return result;
    },
    closeBacklogItem: (id: string, note: string) => request(
      '/v1/backlog/' + encodeURIComponent(id) + '/close',
      parseBacklogMutation,
      {
        method: 'POST',
        body: {
          status: 'dropped',
          receipt: {
            kind: 'dropped_by_owner',
            reference: 'mobile-console',
            at: new Date().toISOString(),
            note,
          },
        },
      },
    ),
    fetchSchedules: (signal?: AbortSignal) => request('/v1/schedules?compact=1', parseSchedules, { signal }),
    runSchedule: (id: string) => request(
      '/v1/schedules/' + encodeURIComponent(id) + '/run',
      parseScheduleRun,
      { method: 'POST', body: {} },
    ),
    fetchResources: () => request(V1_ROUTES.getTelemetryResources, parseResources),
    fetchDelegationBalance: () => request('/v1/delegation/balance', parseBalance),
    fetchGrants: () => request('/v1/grants', parseGrants),
    saveGrants: (content: string, expectedSha256?: string | null) => request('/v1/grants', parseGrants, {
      method: 'PUT', body: { content, expected_sha256: expectedSha256 },
    }),
  };
}

export type DaemonClient = ReturnType<typeof createDaemonClient>;
