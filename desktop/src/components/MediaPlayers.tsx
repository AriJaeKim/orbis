import { useEffect, useState } from "react";
import { boundedQueue } from "../boundedQueue";
import {
  downloadDaemonMedia, isSvgMarkup, orbisMediaUrl, probeDaemonMedia, readWorkspaceFile,
  type DaemonImageSource, type MediaProbe,
} from "../daemonMedia";
import { useNearby } from "../useNearby";
import { MEDIA_CORS, MediaLightbox, type Gallery } from "./MediaLightbox";
import "./richMedia.css";

export function fileName(path: string): string {
  return path.split(/[/\\]/).pop() || path;
}

function mediaUrl(source: DaemonImageSource): string | null {
  try {
    return orbisMediaUrl(source);
  } catch {
    return null;
  }
}

/** The daemon opens the file for every probe, so a long transcript must not ask for all of them at once. */
export const MAX_PROBES = 2;
const enqueueProbe = boundedQueue(MAX_PROBES);
const COLLAPSE_BYTES = 16 * 1024 * 1024;

export function formatSize(bytes: number): string {
  return bytes < 1024 * 1024 ? Math.max(1, Math.round(bytes / 1024)) + " KiB" : (bytes / 1024 / 1024).toFixed(1) + " MiB";
}

function formatDuration(ms: number): string {
  const total = Math.round(ms / 1000);
  return Math.floor(total / 60) + ":" + String(total % 60).padStart(2, "0");
}

export function DownloadButton({ source, label }: { source: DaemonImageSource; label: string }) {
  const [status, setStatus] = useState("");
  const [busy, setBusy] = useState(false);
  async function download() {
    setBusy(true);
    try {
      setStatus(await downloadDaemonMedia(source));
    } catch {
      setStatus("Download failed");
    } finally {
      setBusy(false);
    }
  }
  return (
    <>
      <button type="button" disabled={busy} aria-label={"Download " + label} onClick={() => void download()}>
        Download
      </button>
      {status && <span role="status">{status}</span>}
    </>
  );
}

type PlayerKind = "video" | "audio" | "svg";

interface PlayerProps {
  kind: PlayerKind;
  path: string;
  /** Several videos in one message start closed. */
  crowded: boolean;
  onEnlarge: () => void;
}

function Player({ kind, path, crowded, onEnlarge }: PlayerProps) {
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [probe, setProbe] = useState<MediaProbe | null>(null);
  const [chosen, setChosen] = useState<boolean | null>(null);
  const source: DaemonImageSource = { kind: "local", value: path };
  const url = mediaUrl(source);
  const name = fileName(path);
  const playable = kind !== "svg";
  const { ref, nearby } = useNearby<HTMLElement>();

  // eslint-disable-next-line no-restricted-syntax -- duration and size come from the daemon probe.
  useEffect(() => {
    if (!playable || !nearby) return;
    let cancelled = false;
    // Badges are optional: a failed probe leaves the player as it is.
    const { promise, cancel } = enqueueProbe(() => probeDaemonMedia(path));
    void promise.then(found => { if (!cancelled) setProbe(found); }, () => {});
    return () => {
      cancelled = true;
      cancel();
    };
  }, [path, playable, nearby]);

  if (!url) return null;
  const open = !playable || (chosen ?? !((kind === "video" && crowded) || (probe?.bytes ?? 0) > COLLAPSE_BYTES));
  // No referrerpolicy here: the desktop protocol identifies the app by Origin or Referer.
  const fail = () => setFailed(true);
  return (
    <figure ref={ref} className="fw-media">
      {!open ? null : failed ? (
        <button type="button" aria-label={"Retry " + name}
          onClick={() => { setFailed(false); setAttempt(attempt + 1); }}>
          Media unavailable · Retry
        </button>
      ) : kind === "video" ? (
        <video key={attempt} src={url} controls preload="metadata" playsInline aria-label={name}
          crossOrigin={MEDIA_CORS} onError={fail} />
      ) : kind === "audio" ? (
        <audio key={attempt} src={url} controls preload="metadata" aria-label={name}
          crossOrigin={MEDIA_CORS} onError={fail} />
      ) : (
        <button type="button" className="fw-media-zoom" aria-label={"Enlarge " + name} onClick={onEnlarge}>
          <img key={attempt} src={url} alt={name} loading="lazy" crossOrigin={MEDIA_CORS} onError={fail} />
        </button>
      )}
      <figcaption className="fw-media-bar">
        <span className="fw-media-name">{name}</span>
        {probe?.duration_ms ? <span className="fw-badge">{formatDuration(probe.duration_ms)}</span> : null}
        {probe ? <span className="fw-badge">{formatSize(probe.bytes)}</span> : null}
        {playable && (
          <button type="button" aria-expanded={open} aria-label={(open ? "Collapse " : "Expand ") + name}
            onClick={() => setChosen(!open)}>{open ? "Collapse" : "Expand"}</button>
        )}
        <DownloadButton source={source} label={name} />
      </figcaption>
    </figure>
  );
}

async function copySvgFile(path: string): Promise<string> {
  const { content, binary, truncated } = await readWorkspaceFile(path);
  if (binary || truncated || !isSvgMarkup(content)) throw new Error("Not a complete SVG file.");
  await navigator.clipboard.writeText(content);
  return "Copied";
}

export function SvgFileLightbox({ path, gallery, onClose }: { path: string; gallery?: Gallery; onClose: () => void }) {
  const source: DaemonImageSource = { kind: "local", value: path };
  return <MediaLightbox src={mediaUrl(source) ?? undefined} alt={fileName(path)} onClose={onClose} gallery={gallery}
    onDownload={() => downloadDaemonMedia(source)} onCopySvg={() => copySvgFile(path)} />;
}

export function MediaPlayers({ items }: { items: ReadonlyArray<{ kind: PlayerKind; path: string }> }) {
  const [enlarged, setEnlarged] = useState<number | null>(null);
  if (!items.length) return null;
  const crowded = items.filter(item => item.kind === "video").length > 1;
  const images = items.filter(item => item.kind === "svg" && mediaUrl({ kind: "local", value: item.path }));
  // The list can shrink while a reply streams, so clamp once for both the image and its number.
  const index = enlarged === null || !images.length ? null : enlarged % images.length;
  return (
    <div role="group" aria-label="Message media">
      {items.map(item => (
        <Player key={item.path} {...item} crowded={crowded} onEnlarge={() => setEnlarged(images.indexOf(item))} />
      ))}
      {index !== null && (
        <SvgFileLightbox path={images[index].path} onClose={() => setEnlarged(null)}
          gallery={{
            index, count: images.length,
            onStep: delta => setEnlarged((index + delta + images.length) % images.length),
          }} />
      )}
    </div>
  );
}
