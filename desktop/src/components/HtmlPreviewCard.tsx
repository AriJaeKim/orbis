import { useEffect, useRef, useState } from "react";
import { isLiveTauri } from "../api";
import { boundedQueue } from "../boundedQueue";
import { prepareHtmlPreview, saveTextFile } from "../daemonMedia";
import { isSafeHttpUrl, openExternal } from "../linkTargets";
import {
  buildPreviewSrcdoc, hasScript, MAX_FILE_PREVIEW_CHARS, MAX_PREVIEW_CHARS, previewDocument, PREVIEW_LINK_MESSAGE,
  PREVIEW_SANDBOX,
} from "../previewSandbox";
import { MediaModal } from "./MediaLightbox";
import "./richMedia.css";

/** The daemon parses every preview, so a long transcript must not ask for all of them at once. */
export const MAX_PREPARES = 2;
const enqueuePrepare = boundedQueue(MAX_PREPARES);
const NEARBY_MARGIN = "300px";
const WIDTHS = ["390px", "768px", "100%"] as const;

interface Props {
  title?: string;
  /** Inline source. When absent the daemon reads `path`. */
  html?: string;
  path?: string;
  height?: number;
}

type Loaded = { source: string; srcdoc: string } | { error: string } | null;

const TOO_LARGE = "This HTML is too large to preview.";

function previewError(error: unknown): string {
  const { daemon_code: code, http_status: status } = (error ?? {}) as { daemon_code?: string; http_status?: number };
  if (status === 413 || code === "payload_too_large") return TOO_LARGE;
  if (code === "viewport_height_not_allowed") return "This HTML uses vh units, which previews do not allow.";
  if (status === 400) return "The daemon refused this HTML. A preview needs an HTML document without vh units.";
  if (status === 403) return "The daemon's file policy blocked this preview.";
  if (status === 404) return "The HTML file was not found.";
  return "The preview is unavailable.";
}

function wrap(source: string, shown: string, maxChars: number): Loaded {
  try {
    return { source: shown, srcdoc: buildPreviewSrcdoc(source, maxChars) };
  } catch {
    return { error: TOO_LARGE };
  }
}

function PreviewFrame({ srcdoc, title, width, height, reload }: {
  srcdoc: string; title: string; width: string; height?: number; reload: number;
}) {
  const frame = useRef<HTMLIFrameElement>(null);

  // eslint-disable-next-line no-restricted-syntax -- the frame can ask for one thing: open a web link outside.
  useEffect(() => {
    const receive = ({ source, data }: MessageEvent) => {
      if (!source || source !== frame.current?.contentWindow) return;
      const { type, href } = (data ?? {}) as { type?: unknown; href?: unknown };
      if (type === PREVIEW_LINK_MESSAGE && typeof href === "string" && isSafeHttpUrl(href)) openExternal(href);
    };
    window.addEventListener("message", receive);
    return () => window.removeEventListener("message", receive);
  }, []);

  return (
    <iframe ref={frame} key={reload} className="fw-preview-frame" style={{ width, height }} title={title}
      sandbox={PREVIEW_SANDBOX} referrerPolicy="no-referrer" loading="lazy" srcDoc={srcdoc} />
  );
}

export function HtmlPreviewCard({ title = "HTML preview", html, path, height }: Props) {
  const [fetched, setFetched] = useState<Loaded>(null);
  const [view, setView] = useState<"preview" | "source">("preview");
  const [width, setWidth] = useState<(typeof WIDTHS)[number]>("100%");
  const [open, setOpen] = useState(true);
  const [fullscreen, setFullscreen] = useState(false);
  const [reload, setReload] = useState(0);
  const [status, setStatus] = useState("");

  const card = useRef<HTMLElement>(null);
  const [nearby, setNearby] = useState(typeof IntersectionObserver === "undefined");
  const [wanted, setWanted] = useState(false);
  if (nearby && open && !wanted) setWanted(true);

  // eslint-disable-next-line no-restricted-syntax -- prepare only what the reader scrolls near.
  useEffect(() => {
    if (nearby || !card.current) return;
    const observer = new IntersectionObserver(entries => {
      if (entries.some(entry => entry.isIntersecting)) setNearby(true);
    }, { rootMargin: NEARBY_MARGIN });
    observer.observe(card.current);
    return () => observer.disconnect();
  }, [nearby]);

  // eslint-disable-next-line no-restricted-syntax -- the daemon validates every preview, again on Reload.
  useEffect(() => {
    if (!wanted || (html === undefined && !path)) return;
    let cancelled = false;
    setFetched(null);
    const input = html === undefined ? { path, title } : { html: previewDocument(html), title };
    const { promise, cancel } = enqueuePrepare(() => prepareHtmlPreview(input));
    void promise.then(
      source => {
        if (cancelled) return;
        setFetched(html === undefined ? wrap(source, source, MAX_FILE_PREVIEW_CHARS)
          : wrap(source, html, MAX_PREVIEW_CHARS));
      },
      error => { if (!cancelled) setFetched({ error: previewError(error) }); },
    );
    return () => {
      cancelled = true;
      cancel();
    };
  }, [html, path, title, reload, wanted]);

  const loaded = fetched;
  const ready = loaded && "srcdoc" in loaded ? loaded : null;

  async function copy() {
    try {
      await navigator.clipboard.writeText(ready!.source);
      setStatus("Copied");
    } catch {
      setStatus("Copy failed");
    }
  }

  const controls = (
    <>
      <div role="group" aria-label="View">
        <button type="button" aria-pressed={view === "preview"} onClick={() => setView("preview")}>Preview</button>
        <button type="button" aria-pressed={view === "source"} onClick={() => setView("source")}>Source</button>
      </div>
      <div role="group" aria-label="Viewport width">
        {WIDTHS.map(option => (
          <button key={option} type="button" aria-pressed={width === option} onClick={() => setWidth(option)}>
            {option}
          </button>
        ))}
      </div>
    </>
  );

  function body() {
    if (!loaded) return <p role="status">Loading preview…</p>;
    if (!ready) return <p role="status">{(loaded as { error: string }).error}</p>;
    if (view === "source") return <pre className="fw-preview-source" tabIndex={0}><code>{ready.source}</code></pre>;
    return (
      <>
        {hasScript(ready.source) && isLiveTauri() && (
          <p className="fw-preview-note">Scripts do not run in the desktop app preview.</p>
        )}
        <PreviewFrame srcdoc={ready.srcdoc} title={title} width={width} height={fullscreen ? undefined : height} reload={reload} />
      </>
    );
  }

  return (
    <section ref={card} className="fw-card" aria-label={title}>
      <div className="fw-media-bar">
        <span className="fw-media-name">{title}</span>
        <button type="button" aria-expanded={open} onClick={() => setOpen(!open)}>{open ? "Collapse" : "Expand"}</button>
      </div>
      {open && (
        <>
          <div className="fw-media-bar">
            {controls}
            <button type="button" disabled={!ready} onClick={() => setFullscreen(true)}>Fullscreen</button>
            <button type="button" onClick={() => setReload(reload + 1)}>Reload</button>
            <button type="button" disabled={!ready} onClick={() => void copy()}>Copy</button>
            <button type="button" disabled={!ready}
              onClick={() => saveTextFile("preview.html", ready!.source, "text/html")}>Download</button>
            {status && <span role="status">{status}</span>}
          </div>
          {!fullscreen && body()}
        </>
      )}
      {fullscreen && (
        <MediaModal label={title} onClose={() => setFullscreen(false)} toolbar={controls}>
          {body()}
        </MediaModal>
      )}
    </section>
  );
}
