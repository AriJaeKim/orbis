import { useEffect, useMemo, useState } from "react";
import { isLiveTauri } from "../api";
import { prepareHtmlPreview, saveTextFile } from "../daemonMedia";
import { buildPreviewSrcdoc, hasScript, PREVIEW_SANDBOX } from "../previewSandbox";
import { MediaModal } from "./MediaLightbox";
import "./richMedia.css";

const WIDTHS = ["390px", "768px", "100%"] as const;

interface Props {
  title?: string;
  /** Inline source. When absent the daemon reads `path`. */
  html?: string;
  path?: string;
}

type Loaded = { source: string; srcdoc: string } | { error: string } | null;

function wrap(source: string): Loaded {
  try {
    return { source, srcdoc: buildPreviewSrcdoc(source) };
  } catch {
    return { error: "This HTML is too large to preview." };
  }
}

function PreviewFrame({ srcdoc, title, width, reload }: { srcdoc: string; title: string; width: string; reload: number }) {
  // The frame gets no message bridge: nothing here listens to it.
  return (
    <iframe key={reload} className="fw-preview-frame" style={{ width }} title={title}
      sandbox={PREVIEW_SANDBOX} referrerPolicy="no-referrer" loading="lazy" srcDoc={srcdoc} />
  );
}

export function HtmlPreviewCard({ title = "HTML preview", html, path }: Props) {
  const inline = useMemo(() => (html === undefined ? null : wrap(html)), [html]);
  const [fetched, setFetched] = useState<Loaded>(null);
  const [view, setView] = useState<"preview" | "source">("preview");
  const [width, setWidth] = useState<(typeof WIDTHS)[number]>("100%");
  const [open, setOpen] = useState(true);
  const [fullscreen, setFullscreen] = useState(false);
  const [reload, setReload] = useState(0);
  const [status, setStatus] = useState("");

  // eslint-disable-next-line no-restricted-syntax -- read a file-backed preview from the daemon, again on Reload.
  useEffect(() => {
    if (html !== undefined || !path) return;
    let cancelled = false;
    setFetched(null);
    void prepareHtmlPreview({ path, title }).then(
      source => { if (!cancelled) setFetched(wrap(source)); },
      () => { if (!cancelled) setFetched({ error: "The preview is unavailable." }); },
    );
    return () => { cancelled = true; };
  }, [html, path, title, reload]);

  const loaded = inline ?? fetched;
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
        <PreviewFrame srcdoc={ready.srcdoc} title={title} width={width} reload={reload} />
      </>
    );
  }

  return (
    <section className="fw-card" aria-label={title}>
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
