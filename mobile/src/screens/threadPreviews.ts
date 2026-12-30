import { DaemonError, type DaemonClient } from '../api/daemonClient';
import { IMAGE_BATCH_SIZE, managedUpload } from '../api/threadImages';

export const PREVIEW_HEIGHT = 240;
const MAX_DOWNLOADS = 3;
// ASCII data URIs, including base64 overhead. A single 15 MiB upload still fits.
export const PREVIEW_CACHE_BYTES = 32 * 1024 * 1024;
export const IMAGE_RETRY_MS = 1500;
type Group = { id: string; images: string[]; eager: number; content?: string };
type Layout = { card?: number; images?: number };
type Result = { uri: string } | { failed: true };
type Row = { index: number; reference: string; result?: Result };

export type PendingReply = { content: string; previousId?: string };

export function latestReply(reply?: PendingReply, last?: { id: string; role: string; content: string }) {
  if (!reply) return undefined;
  // A second send can return identical text while history still ends at the previous reply.
  if (last?.role === 'assistant' && last.id !== reply.previousId && last.content === reply.content) return undefined;
  return reply.content;
}

// One per client and thread. Only the viewport and its immediate neighbors need
// native Image views. Spare slots warm the newest reply, even before layout.
export class ThreadPreviews {
  private groups: Group[] = [];
  private layouts = new Map<string, Layout>();
  private top = 0;
  private y = 0;
  private height = 0;
  private results = new Map<string, Result>();
  private deferred = new Map<string, number>();
  private preferred?: string;
  private focused?: string;
  private retries = new Map<string, ReturnType<typeof setTimeout> | null>();
  private running = new Map<string, AbortController>();
  private rows = new Map<string, Row[]>();
  private listeners = new Set<() => void>();
  private layoutPending = false;

  constructor(private readonly fetchImage: DaemonClient['fetchThreadImage'],
    private readonly cacheBytes = PREVIEW_CACHE_BYTES) {}

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  snapshot = (id: string) => this.rows.get(id);
  cachedResult = (reference: string): Result | undefined => {
    const key = managedUpload(reference) ?? reference;
    return this.results.get(key);
  };
  cachedUri = (reference: string): string | undefined => {
    const result = this.cachedResult(reference);
    return result && 'uri' in result ? result.uri : undefined;
  };

  focus(reference?: string) {
    const next = reference ? (managedUpload(reference) ?? reference) : undefined;
    if (this.focused === next) return;
    this.focused = next;
    if (next) this.preferred = next;
    this.update();
  }

  pause() {
    this.focused = undefined;
    this.groups = [];
    this.update();
  }

  show(groups: Group[]) {
    const previous = new Map(this.groups.map(group => [group.id, group]));
    const latest = previous.get('latest');
    this.groups = groups.filter(group => group.images.length).map(group => ({
      ...group, images: group.images.map(ref => managedUpload(ref) ?? ref),
    }));
    // A prompt reply gets a permanent message ID when history catches up.
    // Other new replies may overwrite a workspace file at the very same path.
    for (const group of this.groups) {
      const prior = previous.get(group.id) ?? (group === this.groups.at(-1) ? latest : undefined);
      if (prior && prior.content === group.content && prior.images.length === group.images.length
          && prior.images.every((ref, i) => ref === group.images[i])) continue;
      for (const ref of group.images) {
        if (managedUpload(ref)) continue;
        this.forget(ref);
        this.running.get(ref)?.abort();
      }
    }
    const ids = new Set(groups.map(group => group.id));
    for (const id of this.layouts.keys()) if (!ids.has(id)) this.layouts.delete(id);
    this.update();
  }

  viewport = (y: number, height: number) => {
    if (this.y !== y) this.preferred = undefined;
    this.y = y;
    this.height = height;
    this.update();
  };

  conversation(top: number) {
    this.top = top;
    this.update();
  }

  layout(id: string, part: keyof Layout, y: number) {
    this.layouts.set(id, { ...this.layouts.get(id), [part]: y });
    // React Native can report every card in a long thread in one layout pass.
    if (this.layoutPending) return;
    this.layoutPending = true;
    queueMicrotask(() => {
      this.layoutPending = false;
      this.update();
    });
  }

  decodeFailed(reference: string, result: Result) {
    reference = managedUpload(reference) ?? reference;
    if (this.results.get(reference) !== result) return;
    this.results.set(reference, { failed: true });
    this.update();
  }

  retry(reference: string) {
    reference = managedUpload(reference) ?? reference;
    const result = this.results.get(reference);
    if (!result || !('failed' in result)) return;
    this.preferred = reference;
    this.forget(reference);
    this.update();
  }

  private forget(reference: string) {
    this.results.delete(reference);
    this.deferred.delete(reference);
    const timer = this.retries.get(reference);
    if (timer != null) clearTimeout(timer);
    this.retries.delete(reference);
  }

  private trim(wanted: Set<string>) {
    for (const ref of this.results.keys()) if (!wanted.has(ref)) this.forget(ref);
    if (this.preferred && !wanted.has(this.preferred)) this.preferred = undefined;
    const order = [...wanted];
    if (this.preferred) {
      order.splice(order.indexOf(this.preferred), 1);
      order.unshift(this.preferred);
    }
    let remaining = this.cacheBytes;
    for (const ref of order) {
      const result = this.results.get(ref);
      const size = result && 'uri' in result ? result.uri.length : this.deferred.get(ref);
      if (size === undefined) continue;
      // Remember evicted sizes so eager work cannot download and evict in a loop.
      if (size > remaining) {
        this.deferred.set(ref, size);
        this.results.set(ref, { failed: true });
      } else {
        remaining -= size;
        if (this.deferred.delete(ref)) this.results.delete(ref);
      }
    }
  }

  private update() {
    const wanted = new Set<string>();
    const nearby = new Set<string>();
    if (this.focused) wanted.add(this.focused);
    this.rows.clear();
    for (let i = this.groups.length - 1; i >= 0; i--) {
      const { id, images } = this.groups[i];
      const position = this.layouts.get(id);
      if (position?.card === undefined || position.images === undefined || !this.height) continue;
      const offset = this.y - this.top - position.card - position.images;
      const first = Math.floor(offset / PREVIEW_HEIGHT);
      const end = Math.ceil((offset + this.height) / PREVIEW_HEIGHT);
      const rows: Row[] = [];
      for (let index = Math.max(0, first - 1); index < Math.min(images.length, end + 1); index++) {
        const reference = images[index];
        (index >= first && index < end ? wanted : nearby).add(reference);
        rows.push({ index, reference });
      }
      if (rows.length) this.rows.set(id, rows);
    }
    // Keep every visible row on large displays. Offscreen work only ever
    // fills unused slots in the fixed batch.
    for (const ref of nearby) if (wanted.size < IMAGE_BATCH_SIZE) wanted.add(ref);
    for (let i = this.groups.length - 1; i >= 0 && wanted.size < IMAGE_BATCH_SIZE; i--) {
      const { images, eager } = this.groups[i];
      for (let j = 0; j < eager && wanted.size < IMAGE_BATCH_SIZE; j++) wanted.add(images[j]);
    }
    this.trim(wanted);
    for (const rows of this.rows.values()) {
      for (const row of rows) row.result = this.results.get(row.reference);
    }
    const pending = [...wanted].filter(ref => !this.results.has(ref));
    const priority = new Set(pending.slice(0, MAX_DOWNLOADS));
    // An obsolete request retains its slot until it settles. Even a transport
    // that ignores abort cannot grow the number of outstanding requests.
    for (const [ref, controller] of this.running) {
      if (!priority.has(ref)) controller.abort();
      if (!wanted.has(ref)) this.retries.delete(ref);
    }
    for (const ref of priority) {
      if (this.running.size >= MAX_DOWNLOADS) break;
      if (!this.running.has(ref)) void this.load(ref);
    }
    for (const listener of this.listeners) listener();
  }

  private async load(reference: string) {
    const controller = new AbortController();
    this.running.set(reference, controller);
    try {
      const uri = await this.fetchImage(reference, controller.signal);
      if (!controller.signal.aborted) {
        this.retries.delete(reference);
        this.results.set(reference, { uri });
      }
    } catch (error) {
      if (controller.signal.aborted) return;
      this.results.set(reference, { failed: true });
      if (!this.retries.has(reference) && error instanceof DaemonError &&
          (error.status === undefined || [408, 429].includes(error.status) || error.status >= 500)) {
        this.retries.set(reference, setTimeout(() => {
          this.retries.set(reference, null);
          this.results.delete(reference);
          this.update();
        }, IMAGE_RETRY_MS));
      }
    } finally {
      this.running.delete(reference);
      this.update();
    }
  }
}
