import { memo, useEffect, useMemo, useRef, useState } from "react";
import { imageSources } from "../transcriptImagePaths";
import { readDaemonImage, type DaemonImageSource } from "../daemonThreads";
import type { TranscriptMedia } from "../threadTranscript";
import { downloadDaemonMedia } from "../daemonMedia";
import { MediaLightbox, type Gallery } from "./MediaLightbox";

const MAX_READS = 3;
const IMAGE_BATCH_SIZE = 8;
const MAX_CACHE_ENTRIES = 32;
const RETRY_DELAYS_MS = [500, 1500, 4000] as const;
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

function readCachedImage(key: string): string | undefined {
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

export function clearTranscriptImageCache() {
  imageCache.clear();
  inflight.clear();
  pending.clear();
}

function isTransientError(err: unknown): boolean {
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

function acquireImage(source: DaemonImageSource): { promise: Promise<string>; cancel: () => void } {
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

function imageLabel({ kind, value }: DaemonImageSource): string {
  return kind === "t3" ? "T3 image" : value.split("/").pop() || "Attached image";
}

/** The lightbox over a message's images; a neighbour not yet shown is read on demand. */
function GalleryLightbox({ source, gallery, onClose }: { source: DaemonImageSource; gallery: Gallery; onClose: () => void }) {
  const { kind, value } = source;
  const key = kind + ":" + value;
  const [loaded, setLoaded] = useState<{ key: string; url: string } | null>(null);
  const src = readCachedImage(key) ?? (loaded?.key === key ? loaded.url : undefined);

  // eslint-disable-next-line no-restricted-syntax -- read the neighbour, and drop the read on the next step.
  useEffect(() => {
    if (readCachedImage(key)) return;
    let cancelled = false;
    const { promise, cancel } = acquireImage({ kind, value });
    void promise.then(url => { if (!cancelled) setLoaded({ key, url }); }, () => {});
    return () => {
      cancelled = true;
      cancel();
    };
  }, [key, kind, value]);

  return <MediaLightbox src={src} alt={imageLabel(source)} onClose={onClose} gallery={gallery}
    onDownload={() => downloadDaemonMedia({ kind, value })} />;
}

function PrivateImage({ kind, value, onOpen }: DaemonImageSource & { onOpen: () => void }) {
  const key = kind + ":" + value;
  const frame = useRef<HTMLDivElement>(null);
  const retriesRef = useRef(0);
  const retryTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [nearby, setNearby] = useState(typeof IntersectionObserver === "undefined");
  const [src, setSrc] = useState<string | undefined>(() => readCachedImage(key));
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const label = imageLabel({ kind, value });

  // eslint-disable-next-line no-restricted-syntax -- Observe the real scroll viewport before starting transport.
  useEffect(() => {
    if (typeof IntersectionObserver === "undefined" || !frame.current) return;
    const observer = new IntersectionObserver(([entry]) => setNearby(entry.isIntersecting), { rootMargin: "300px" });
    observer.observe(frame.current);
    return () => observer.disconnect();
  }, []);

  // eslint-disable-next-line no-restricted-syntax -- Clear pending backoff timers on unmount.
  useEffect(() => () => {
    if (retryTimerRef.current !== null) {
      clearTimeout(retryTimerRef.current);
      retryTimerRef.current = null;
    }
  }, []);

  // eslint-disable-next-line no-restricted-syntax -- Cancel queued daemon reads and invalidate in-flight results on cleanup.
  useEffect(() => {
    if (src || !nearby || failed) return;
    const cached = readCachedImage(key);
    if (cached) {
      setSrc(cached);
      return;
    }
    let cancelled = false;
    const { promise, cancel } = acquireImage({ kind, value });
    void promise.then(
      url => {
        if (cancelled) return;
        retriesRef.current = 0;
        setSrc(url);
      },
      err => {
        if (cancelled) return;
        setFailed(true);
        if (isTransientError(err) && retriesRef.current < RETRY_DELAYS_MS.length) {
          const delay = RETRY_DELAYS_MS[retriesRef.current++];
          if (retryTimerRef.current !== null) clearTimeout(retryTimerRef.current);
          retryTimerRef.current = setTimeout(() => {
            retryTimerRef.current = null;
            setFailed(false);
            setAttempt(n => n + 1);
          }, delay);
        }
      },
    );
    return () => {
      cancelled = true;
      cancel();
      // An already dispatched read retains its slot until the daemon settles.
    };
  }, [nearby, failed, attempt, kind, value, key, src]);

  function handleRetry() {
    if (retryTimerRef.current !== null) {
      clearTimeout(retryTimerRef.current);
      retryTimerRef.current = null;
    }
    retriesRef.current = 0;
    imageCache.delete(key);
    setSrc(undefined);
    setFailed(false);
    setAttempt(n => n + 1);
  }

  return (
    <div ref={frame} style={{ height: 240, display: "grid", gridTemplateColumns: "minmax(0, 1fr)", placeItems: "center" }}>
      {failed ? (
        <button type="button" onClick={handleRetry} aria-label={"Retry image " + label}>
          Image unavailable · Retry
        </button>
      ) : src ? (
        <button type="button" className="fw-media-zoom" aria-label={"Enlarge " + label} onClick={onOpen}>
          <img src={src} alt={label} decoding="async" referrerPolicy="no-referrer"
            style={{ maxWidth: "100%", maxHeight: 240, objectFit: "contain" }}
            onError={() => {
              imageCache.delete(key);
              setSrc(undefined);
              setFailed(true);
            }} />
        </button>
      ) : <span>Loading image…</span>}
    </div>
  );
}

export const TranscriptImages = memo(function TranscriptImages({ text, images }: TranscriptMedia & { text: string }) {
  const sources = useMemo(() => imageSources(text, images), [text, images]);
  const [limit, setLimit] = useState(IMAGE_BATCH_SIZE);
  const more = useRef<HTMLButtonElement>(null);
  const hasMore = sources.length > limit;
  const [opened, setOpened] = useState<number | null>(null);
  const shown = opened === null ? undefined : sources[opened];

  // eslint-disable-next-line no-restricted-syntax -- Recheck the button's new position after each batch.
  useEffect(() => {
    if (!hasMore || !more.current || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(([entry]) => {
      if (entry.isIntersecting) setLimit(count => count === limit ? count + IMAGE_BATCH_SIZE : count);
    });
    observer.observe(more.current);
    return () => observer.disconnect();
  }, [hasMore, limit]);

  if (!sources.length) return null;
  return (
    <div role="group" aria-label="Message images">
      {sources.slice(0, limit).map(([key, source], index) => (
        <PrivateImage key={key} {...source} onOpen={() => setOpened(index)} />
      ))}
      {shown && (
        <GalleryLightbox source={shown[1]} onClose={() => setOpened(null)} gallery={{
          index: opened!, count: sources.length,
          onStep: delta => setOpened(at => ((at ?? 0) + delta + sources.length) % sources.length),
        }} />
      )}
      {hasMore && (
        <button ref={more} type="button" onClick={() => setLimit(limit + IMAGE_BATCH_SIZE)}>Show more images</button>
      )}
    </div>
  );
});
