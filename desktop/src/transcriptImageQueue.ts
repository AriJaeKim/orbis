// Bounded, shared reads of private transcript images.
import { readDaemonImage, type DaemonImageSource } from "./daemonThreads";

const MAX_READS = 3;
const MAX_CACHE_ENTRIES = 32;
const RASTER_DATA_URL = /^data:image\/(png|jpeg|webp|gif);base64,/;

interface QueuedRead {
  key: string;
  source: DaemonImageSource;
  promise: Promise<string>;
  resolve: (url: string) => void;
  reject: (err: unknown) => void;
  subscribers: number;
  started: boolean;
}

const pending = new Set<QueuedRead>();
const inflight = new Map<string, QueuedRead>();
const imageCache = new Map<string, string>();
let active = 0;

export function readCachedImage(key: string): string | undefined {
  const hit = imageCache.get(key);
  if (hit === undefined) return undefined;
  imageCache.delete(key);
  imageCache.set(key, hit);
  return hit;
}

function storeCachedImage(key: string, url: string) {
  imageCache.delete(key);
  imageCache.set(key, url);
  while (imageCache.size > MAX_CACHE_ENTRIES) {
    const oldest = imageCache.keys().next().value;
    if (oldest === undefined) break;
    imageCache.delete(oldest);
  }
}

export function dropCachedImage(key: string) {
  imageCache.delete(key);
}

export function clearTranscriptImageCache() {
  imageCache.clear();
  inflight.clear();
  pending.clear();
}

export function isTransientError(err: unknown): boolean {
  if (err && typeof err === "object" && "code" in err) {
    const code = (err as { code?: unknown }).code;
    if (code === "invalid_input" || code === "malformed_response") return false;
  }
  return true;
}

function drain() {
  while (active < MAX_READS && pending.size) {
    const job = pending.values().next().value!;
    pending.delete(job);
    if (job.subscribers <= 0) {
      inflight.delete(job.key);
      continue;
    }
    job.started = true;
    active++;
    void readDaemonImage(job.source).then(
      url => {
        if (RASTER_DATA_URL.test(url)) {
          storeCachedImage(job.key, url);
          job.resolve(url);
        } else {
          job.reject({ code: "malformed_response" });
        }
      },
      err => job.reject(err),
    ).finally(() => {
      inflight.delete(job.key);
      active--;
      drain();
    });
  }
}

export function acquireImage(source: DaemonImageSource): { promise: Promise<string>; cancel: () => void } {
  const key = source.kind + ":" + source.value;
  let job = inflight.get(key);
  if (!job) {
    let resolve!: (url: string) => void;
    let reject!: (err: unknown) => void;
    const promise = new Promise<string>((res, rej) => {
      resolve = res;
      reject = rej;
    });
    // Prevent unhandled rejection if all subscribers cancel after the read starts.
    promise.catch(() => {});
    job = { key, source, promise, resolve, reject, subscribers: 0, started: false };
    inflight.set(key, job);
    pending.add(job);
    // Let StrictMode cleanup cancel the first mount before starting transport.
    queueMicrotask(drain);
  }
  job.subscribers++;
  const owned = job;
  let released = false;
  return {
    promise: owned.promise,
    cancel() {
      if (released) return;
      released = true;
      owned.subscribers--;
      if (!owned.started && owned.subscribers <= 0) {
        pending.delete(owned);
        inflight.delete(owned.key);
      }
    },
  };
}
