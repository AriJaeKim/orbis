import { useState } from "react";
import { downloadDaemonMedia, orbisMediaUrl, type DaemonImageSource } from "../daemonMedia";
import { MediaLightbox } from "./MediaLightbox";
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

function Player({ kind, path }: { kind: "video" | "audio" | "svg"; path: string }) {
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [open, setOpen] = useState(false);
  const source: DaemonImageSource = { kind: "local", value: path };
  const url = mediaUrl(source);
  const name = fileName(path);
  if (!url) return null;
  // No referrerpolicy here: the desktop protocol identifies the app by Origin or Referer.
  const fail = () => setFailed(true);
  return (
    <figure className="fw-media">
      {failed ? (
        <button type="button" aria-label={"Retry " + name}
          onClick={() => { setFailed(false); setAttempt(attempt + 1); }}>
          Media unavailable · Retry
        </button>
      ) : kind === "video" ? (
        <video key={attempt} src={url} controls preload="metadata" playsInline aria-label={name} onError={fail} />
      ) : kind === "audio" ? (
        <audio key={attempt} src={url} controls preload="metadata" aria-label={name} onError={fail} />
      ) : (
        <button type="button" className="fw-media-zoom" aria-label={"Enlarge " + name} onClick={() => setOpen(true)}>
          <img key={attempt} src={url} alt={name} loading="lazy" onError={fail} />
        </button>
      )}
      <figcaption className="fw-media-bar">
        <span className="fw-media-name">{name}</span>
        <DownloadButton source={source} label={name} />
      </figcaption>
      {open && <MediaLightbox src={url} alt={name} onClose={() => setOpen(false)}
        onDownload={() => downloadDaemonMedia(source)} />}
    </figure>
  );
}

export function MediaPlayers({ items }: { items: ReadonlyArray<{ kind: "video" | "audio" | "svg"; path: string }> }) {
  if (!items.length) return null;
  return (
    <div role="group" aria-label="Message media">
      {items.map(item => <Player key={item.path} {...item} />)}
    </div>
  );
}
