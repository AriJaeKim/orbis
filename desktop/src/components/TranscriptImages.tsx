import { memo, useEffect, useMemo, useRef, useState } from "react";
import { imageSources } from "../transcriptImagePaths";
import { readDaemonImage, type DaemonImageSource } from "../daemonThreads";
import type { TranscriptMedia } from "../threadTranscript";

const MAX_READS = 3;
const IMAGE_BATCH_SIZE = 8;
const pending = new Set<() => Promise<void>>();
let active = 0;

function drain() {
  while (active < MAX_READS && pending.size) {
    const next = pending.values().next().value!;
    pending.delete(next);
    active++;
    void next().finally(() => {
      active--;
      drain();
    });
  }
}

function PrivateImage({ kind, value }: DaemonImageSource) {
  const frame = useRef<HTMLDivElement>(null);
  const [nearby, setNearby] = useState(typeof IntersectionObserver === "undefined");
  const [src, setSrc] = useState<string>();
  const [failed, setFailed] = useState(false);
  const label = kind === "t3" ? "T3 image" : value.split("/").pop() || "Attached image";

  // eslint-disable-next-line no-restricted-syntax -- Observe the real scroll viewport and release offscreen image bytes.
  useEffect(() => {
    if (typeof IntersectionObserver === "undefined" || !frame.current) return;
    const observer = new IntersectionObserver(([entry]) => setNearby(entry.isIntersecting), { rootMargin: "300px" });
    observer.observe(frame.current);
    return () => observer.disconnect();
  }, []);

  // eslint-disable-next-line no-restricted-syntax -- Cancel queued daemon reads and invalidate in-flight results on cleanup.
  useEffect(() => {
    if (!nearby || failed) {
      setSrc(undefined);
      return;
    }
    let cancelled = false;
    const load = async () => {
      try {
        const url = await readDaemonImage({ kind, value });
        if (cancelled) return;
        if (/^data:image\/(png|jpeg|webp|gif);base64,/.test(url)) setSrc(url);
        else setFailed(true);
      } catch {
        if (!cancelled) setFailed(true);
      }
    };
    pending.add(load);
    // Let StrictMode cleanup cancel the first mount before starting transport.
    queueMicrotask(drain);
    return () => {
      cancelled = true;
      pending.delete(load);
      // An already dispatched read retains its slot until the daemon settles.
    };
  }, [nearby, failed, kind, value]);

  return (
    <div ref={frame} style={{ height: 240, display: "grid", gridTemplateColumns: "minmax(0, 1fr)", placeItems: "center" }}>
      {failed ? (
        <button type="button" onClick={() => setFailed(false)} aria-label={"Retry image " + label}>
          Image unavailable · Retry
        </button>
      ) : src ? (
        <img src={src} alt={label} decoding="async" referrerPolicy="no-referrer"
          style={{ maxWidth: "100%", maxHeight: 240, objectFit: "contain" }}
          onError={() => setFailed(true)} />
      ) : <span>Loading image…</span>}
    </div>
  );
}

export const TranscriptImages = memo(function TranscriptImages({ text, images }: TranscriptMedia & { text: string }) {
  const sources = useMemo(() => imageSources(text, images), [text, images]);
  const [limit, setLimit] = useState(IMAGE_BATCH_SIZE);
  const more = useRef<HTMLButtonElement>(null);
  const hasMore = sources.length > limit;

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
      {sources.slice(0, limit).map(([key, source]) => <PrivateImage key={key} {...source} />)}
      {hasMore && (
        <button ref={more} type="button" onClick={() => setLimit(limit + IMAGE_BATCH_SIZE)}>Show more images</button>
      )}
    </div>
  );
});
