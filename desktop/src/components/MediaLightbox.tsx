import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import "./richMedia.css";

interface ModalProps {
  label: string;
  onClose: () => void;
  toolbar?: React.ReactNode;
  children: React.ReactNode;
}

/** A full-window dialog: Escape and the backdrop close it, and focus returns to the opener. */
export function MediaModal({ label, onClose, toolbar, children }: ModalProps) {
  const dialog = useRef<HTMLDivElement>(null);
  const close = useRef<HTMLButtonElement>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  // eslint-disable-next-line no-restricted-syntax -- move focus into the dialog and restore it on close.
  useEffect(() => {
    const opener = document.activeElement as HTMLElement | null;
    close.current?.focus();
    const key = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        onCloseRef.current();
        return;
      }
      if (event.key !== "Tab" || !dialog.current) return;
      const items = [...dialog.current.querySelectorAll<HTMLElement>("button:enabled, iframe, [tabindex='0']")];
      const first = items[0];
      const last = items[items.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last?.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first?.focus();
      }
    };
    document.addEventListener("keydown", key, true);
    return () => {
      document.removeEventListener("keydown", key, true);
      opener?.focus?.();
    };
  }, []);

  return createPortal(
    <div ref={dialog} className="fw-modal" role="dialog" aria-modal="true" aria-label={label}
      onClick={event => { if (event.target === event.currentTarget) onClose(); }}>
      <div className="fw-modal-bar">
        <span className="fw-media-name">{label}</span>
        {toolbar}
        <button ref={close} type="button" onClick={onClose}>Close</button>
      </div>
      <div className="fw-modal-body" onClick={event => { if (event.target === event.currentTarget) onClose(); }}>
        {children}
      </div>
    </div>,
    document.body,
  );
}

export interface Gallery {
  index: number;
  count: number;
  onStep: (delta: number) => void;
}

interface LightboxProps {
  /** Absent while a gallery neighbour is still loading. */
  src?: string;
  alt: string;
  onClose: () => void;
  onDownload?: () => Promise<string> | string;
  gallery?: Gallery;
}

const ZOOM_MIN = 50;
const ZOOM_MAX = 400;
const ZOOM_STEP = 25;
const SVG_DATA = /^data:image\/svg\+xml[^,]*,/i;

const clampZoom = (zoom: number) => Math.min(ZOOM_MAX, Math.max(ZOOM_MIN, zoom));

/** CORS mode makes the web view name the app's origin, which orbis-media requires. */
export const MEDIA_CORS = "anonymous";

function copyRaster(image: HTMLImageElement): Promise<void> {
  const blob = new Promise<Blob>((resolve, reject) => {
    const canvas = document.createElement("canvas");
    canvas.width = image.naturalWidth || image.width;
    canvas.height = image.naturalHeight || image.height;
    canvas.getContext("2d")!.drawImage(image, 0, 0, canvas.width, canvas.height);
    canvas.toBlob(made => (made ? resolve(made) : reject(new Error("empty"))), "image/png");
  });
  return navigator.clipboard.write([new ClipboardItem({ "image/png": blob })]);
}

/** Images, including SVG, render only through <img>, so their markup never runs. */
export function MediaLightbox({ src, alt, onClose, onDownload, gallery }: LightboxProps) {
  // Zoom, size and status belong to one image; a gallery step starts afresh.
  const [view, setView] = useState<{ src?: string; zoom: number | null; width: number; height: number; status: string }>(
    { src, zoom: null, width: 0, height: 0, status: "" });
  const { zoom, width, height, status } = view.src === src ? view : { zoom: null, width: 0, height: 0, status: "" };
  const update = (change: Partial<typeof view>) =>
    setView(old => ({ ...(old.src === src ? old : { src, zoom: null, width: 0, height: 0, status: "" }), ...change }));
  const zoomBy = (delta: number) => update({ zoom: clampZoom((zoom ?? 100) + delta) });
  const pane = useRef<HTMLDivElement>(null);
  const image = useRef<HTMLImageElement>(null);
  const drag = useRef<{ x: number; y: number; left: number; top: number } | null>(null);
  const keys = useRef<(event: KeyboardEvent) => void>(() => {});
  const wheel = useRef<(event: WheelEvent) => void>(() => {});
  keys.current = event => {
    if (event.ctrlKey || event.metaKey || event.altKey) return;
    if (event.key === "ArrowLeft") gallery?.onStep(-1);
    else if (event.key === "ArrowRight") gallery?.onStep(1);
    else if (event.key === "+" || event.key === "=") zoomBy(ZOOM_STEP);
    else if (event.key === "-") zoomBy(-ZOOM_STEP);
    else if (event.key === "0") update({ zoom: null });
    else if (event.key === "1") update({ zoom: 100 });
    else return;
    event.preventDefault();
  };
  wheel.current = event => {
    event.preventDefault();
    zoomBy(event.deltaY < 0 ? ZOOM_STEP : -ZOOM_STEP);
  };

  // eslint-disable-next-line no-restricted-syntax -- shortcuts, and a wheel listener that may cancel scrolling.
  useEffect(() => {
    const key = (event: KeyboardEvent) => keys.current(event);
    const turn = (event: WheelEvent) => wheel.current(event);
    const element = pane.current;
    document.addEventListener("keydown", key);
    element?.addEventListener("wheel", turn, { passive: false });
    return () => {
      document.removeEventListener("keydown", key);
      element?.removeEventListener("wheel", turn);
    };
  }, []);

  async function run(action: () => Promise<string> | string, failure: string) {
    try {
      update({ status: await action() });
    } catch {
      update({ status: failure });
    }
  }
  const svg = src && SVG_DATA.test(src) ? src.replace(SVG_DATA, "") : null;

  return (
    <MediaModal label={alt} onClose={onClose} toolbar={<>
      {gallery && gallery.count > 1 && <div role="group" aria-label="Gallery">
        <button type="button" aria-label="Previous image" onClick={() => gallery.onStep(-1)}>‹</button>
        <span>{gallery.index + 1} / {gallery.count}</span>
        <button type="button" aria-label="Next image" onClick={() => gallery.onStep(1)}>›</button>
      </div>}
      <div role="group" aria-label="Zoom">
        <button type="button" aria-label="Zoom out" disabled={zoom === ZOOM_MIN} onClick={() => zoomBy(-ZOOM_STEP)}>−</button>
        <span>{zoom === null ? "Fit" : zoom + "%"}</span>
        <button type="button" aria-label="Zoom in" disabled={zoom === ZOOM_MAX} onClick={() => zoomBy(ZOOM_STEP)}>+</button>
        <button type="button" aria-pressed={zoom === null} onClick={() => update({ zoom: null })}>Fit</button>
        <button type="button" aria-label="Actual size" aria-pressed={zoom === 100}
          onClick={() => update({ zoom: zoom === 100 ? null : 100 })}>1:1</button>
      </div>
      {width > 0 && <span className="fw-badge">{width} × {height}</span>}
      <button type="button" disabled={!src} onClick={() => void run(
        () => copyRaster(image.current!).then(() => "Copied"), "Copy failed")}>Copy image</button>
      {svg !== null && <button type="button" onClick={() => void run(
        () => navigator.clipboard.writeText(decodeURIComponent(svg)).then(() => "Copied"), "Copy failed")}>Copy SVG</button>}
      {onDownload && <button type="button" onClick={() => void run(onDownload, "Download failed")}>Download</button>}
      {status && <span role="status">{status}</span>}
    </>}>
      <div ref={pane} className={zoom === null ? "fw-lightbox-pane" : "fw-lightbox-pane fw-lightbox-pan"}
        onClick={event => { if (event.target === event.currentTarget) onClose(); }}
        onPointerDown={event => {
          if (zoom === null || event.button !== 0) return;
          const { scrollLeft: left, scrollTop: top } = event.currentTarget;
          drag.current = { x: event.clientX, y: event.clientY, left, top };
          event.currentTarget.setPointerCapture?.(event.pointerId);
        }}
        onPointerMove={event => {
          if (!drag.current) return;
          event.currentTarget.scrollLeft = drag.current.left - (event.clientX - drag.current.x);
          event.currentTarget.scrollTop = drag.current.top - (event.clientY - drag.current.y);
        }}
        onPointerUp={() => { drag.current = null; }}
        onPointerCancel={() => { drag.current = null; }}>
        {src ? (
          <img ref={image} key={src} src={src} alt={alt} draggable={false} crossOrigin={MEDIA_CORS}
            className={zoom === null ? "fw-lightbox-fit" : "fw-lightbox-actual"}
            style={zoom === null ? undefined : { width: width ? width * zoom / 100 : zoom + "%" }}
            onDoubleClick={() => update({ zoom: zoom === null ? 100 : null })}
            onLoad={event => update({ width: event.currentTarget.naturalWidth, height: event.currentTarget.naturalHeight })} />
        ) : <span>Loading image…</span>}
      </div>
    </MediaModal>
  );
}
