import { V1_ROUTES } from '../generated/v1-client';
import type { Connection } from './connection';
import { DaemonError, type DaemonFetch } from './daemonClient';
import { InvalidDaemonResponse } from './contracts';

export type Frame = { event: string; id: string | null; data: string };
const MAX_FRAME_CHARS = 256 * 1024;
const CURSOR = /^[a-zA-Z0-9_-]{1,128}-[0-9]{1,20}$/;
// The daemon sends a keepalive every 20 s. Silence this long means the route died, as on a VPN roam.
const IDLE_MS = 35_000;

/** The event stream refused the bearer token. Retrying with the same token cannot succeed. */
export class SseAuthError extends DaemonError {
  constructor() { super('Unable to open the event stream.', 401); }
}

function parse(frame: string): Frame | null {
  let id: string | null = null;
  let event = 'message';
  const data: string[] = [];
  for (const line of frame.split(/\r?\n/)) {
    if (!line || line.startsWith(':')) continue;
    const colon = line.indexOf(':');
    const field = colon < 0 ? line : line.slice(0, colon);
    const value = colon < 0 ? '' : line.slice(colon + 1).replace(/^ /, '');
    if (field === 'event') event = value || 'message';
    if (field === 'data') data.push(value);
    if (field === 'id') {
      if (!value) id = null;
      else if (!CURSOR.test(value)) throw new InvalidDaemonResponse();
      else id = value;
    }
  }
  return data.length ? { id, event, data: data.join('\n') } : null;
}

export async function streamOnce(
  connection: Connection, transport: DaemonFetch, cursor: string | null, signal: AbortSignal,
  connected: () => Promise<void>, consume: (frame: Frame) => Promise<void>,
  onActivity: () => void = () => {},
) {
  const headers: Record<string, string> = {
    Authorization: 'Bearer ' + connection.token, Accept: 'text/event-stream',
  };
  if (cursor && CURSOR.test(cursor)) headers['Last-Event-ID'] = cursor;
  const controller = new AbortController();
  const stop = () => controller.abort();
  if (signal.aborted) return;
  signal.addEventListener('abort', stop);
  let timer = setTimeout(stop, IDLE_MS);
  try {
    const response = await transport(connection.serverUrl + V1_ROUTES.getEventsStream, {
      method: 'GET', headers, signal: controller.signal, credentials: 'omit', redirect: 'error',
    });
    clearTimeout(timer);
    if (response.status === 401) throw new SseAuthError();
    if (!response.ok) throw new DaemonError('Unable to open the event stream.', response.status);
    if (!response.body || response.headers?.get('content-type')?.split(';')[0].trim().toLowerCase() !== 'text/event-stream') {
      throw new InvalidDaemonResponse();
    }
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = '';
    let firstChunk = true;
    try {
      // Subscribe before taking the snapshot to avoid losing concurrent changes.
      await connected();
      while (!controller.signal.aborted) {
        timer = setTimeout(stop, IDLE_MS);
        const { value, done } = await reader.read();
        clearTimeout(timer);
        if (done) break;
        if (value && value.byteLength > MAX_FRAME_CHARS * 4) throw new InvalidDaemonResponse();
        let chunk = decoder.decode(value, { stream: true });
        if (firstChunk && chunk.length > 0) {
          firstChunk = false;
          if (chunk.startsWith('\uFEFF')) chunk = chunk.slice(1);
        }
        buffer += chunk;
        let boundary;
        while ((boundary = /\r?\n\r?\n/.exec(buffer))) {
          if (boundary.index > MAX_FRAME_CHARS) throw new InvalidDaemonResponse();
          const block = buffer.slice(0, boundary.index);
          const frame = parse(block);
          buffer = buffer.slice(boundary.index + boundary[0].length);
          if (controller.signal.aborted) return;
          if (frame) await consume(frame);
          // A keepalive comment or a consumed frame is progress. Opening the stream is not.
          if (frame || /^:/m.test(block)) onActivity();
        }
        if (buffer.length > MAX_FRAME_CHARS) throw new InvalidDaemonResponse();
      }
    } finally {
      controller.abort();
      await reader.cancel().catch(() => {});
    }
  } finally {
    clearTimeout(timer);
    signal.removeEventListener('abort', stop);
    controller.abort();
  }
}
