import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import "./richMedia.css";

interface ModalProps {
  label: string;
  onClose: () => void;
  toolbar?: React.ReactNode;
  children: React.ReactNode;
}

const FOCUSABLE = "button:enabled, input:enabled:not([type='hidden']), select:enabled, textarea:enabled, a[href], iframe, "
  + "video[controls], audio[controls], [tabindex='0']:not([data-focus-end])";
/** Open dialogs, innermost last. Only that one takes keys, and the app behind stays inert. */
const openDialogs: object[] = [];
let appWasInert = false;

function enterDialog(id: object) {
  const app = document.getElementById("root");
  if (!openDialogs.length && app) {
    appWasInert = app.inert;
    app.inert = true;
  }
  openDialogs.push(id);
}

function leaveDialog(id: object) {
  openDialogs.splice(openDialogs.indexOf(id), 1);
  const app = document.getElementById("root");
  if (!openDialogs.length && app) app.inert = appWasInert;
}

/** A full-window dialog: Escape and the backdrop close it, and focus returns to the opener. */
export function MediaModal({ label, onClose, toolbar, children }: ModalProps) {
  const dialog = useRef<HTMLDivElement>(null);
  const close = useRef<HTMLButtonElement>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const pressed = useRef<EventTarget | null>(null);
  /** The click that ends a drag lands on a shared ancestor, so the press must start there too. */
  const backdrop = (event: React.MouseEvent) => {
    const start = pressed.current ?? event.currentTarget;
    pressed.current = null;
    if (event.target === event.currentTarget && start === event.currentTarget) onClose();
  };
  const focusables = () => [...dialog.current?.querySelectorAll<HTMLElement>(FOCUSABLE) ?? []];

  // eslint-disable-next-line no-restricted-syntax -- move focus into the dialog and restore it on close.
  useEffect(() => {
    const opener = document.activeElement as HTMLElement | null;
    const id = {};
    enterDialog(id);
    close.current?.focus();
    const key = (event: KeyboardEvent) => {
      if (openDialogs[openDialogs.length - 1] !== id) return;
      if (event.key === "Escape") {
        event.stopPropagation();
        onCloseRef.current();
        return;
      }
      if (event.key !== "Tab") return;
      const items = focusables();
      const edge = event.shiftKey ? items[0] : items[items.length - 1];
      const inside = items.includes(document.activeElement as HTMLElement);
      if (inside && document.activeElement !== edge) return;
      event.preventDefault();
      (event.shiftKey ? items[items.length - 1] : items[0])?.focus();
    };
    document.addEventListener("keydown", key, true);
    return () => {
      document.removeEventListener("keydown", key, true);
      // An inert app cannot take focus.
      leaveDialog(id);
      opener?.focus?.();
    };
  }, []);

  return createPortal(
    <div ref={dialog} className="fw-modal" role="dialog" aria-modal="true" aria-label={label}
      onPointerDownCapture={event => { pressed.current = event.target; }} onClick={backdrop}>
      <div className="fw-modal-bar">
        <span className="fw-media-name">{label}</span>
        {toolbar}
        <button ref={close} type="button" onClick={onClose}>Close</button>
      </div>
      <div className="fw-modal-body" onClick={backdrop}>
        {children}
      </div>
      {/* Keys pressed inside a frame never reach this document. Tabbing out of one lands here. */}
      <span tabIndex={0} data-focus-end="" onFocus={() => focusables()[0]?.focus()} />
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
  /** Copies the markup of an SVG that `src` does not itself carry, and returns the status to show. */
  onCopySvg?: () => Promise<string>;
  /** Shown in place of the image, with Retry. */
  error?: string;
  onRetry?: () => void;
  gallery?: Gallery;
}

const ZOOM_MIN = 50;
const ZOOM_MAX = 400;
const ZOOM_STEP = 25;
/** A press that moves less than this is a click, not a pan. */
const PAN_THRESHOLD_PX = 4;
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

interface View {
  src?: string;
  zoom: number | null;
  width: number;
  height: number;
  status: string;
  /** The image element could not load or decode `src`. */
  broken: boolean;
  attempt: number;
}
const FRESH: View = { zoom: null, width: 0, height: 0, status: "", broken: false, attempt: 0 };

/** Images, including SVG, render only through <img>, so their markup never runs. */
export function MediaLightbox({ src, alt, onClose, onDownload, onCopySvg, error, onRetry, gallery }: LightboxProps) {
  // Zoom, size and status belong to one image; a gallery step starts afresh.
  const [view, setView] = useState<View>({ ...FRESH, src });
  const { zoom, width, height, status, broken, attempt } = view.src === src ? view : FRESH;
  const update = (change: Partial<View>) =>
    setView(old => ({ ...(old.src === src ? old : { ...FRESH, src }), ...change }));
  const message = error ?? (broken ? "This image is unavailable." : null);
  const zoomBy = (delta: number) => update({ zoom: clampZoom((zoom ?? 100) + delta) });
  const pane = useRef<HTMLDivElement>(null);
  const image = useRef<HTMLImageElement>(null);
  /** The last press: `held` while it can pan, kept until the click it causes has been judged. */
  const press = useRef<{
    x: number; y: number; left: number; top: number; onPane: boolean; held: boolean; panned: boolean;
  } | null>(null);
  const release = () => { if (press.current) press.current.held = false; };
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
  const copySvg = onCopySvg ?? (svg === null ? undefined
    : () => navigator.clipboard.writeText(decodeURIComponent(svg)).then(() => "Copied"));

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
      <button type="button" disabled={!src || message !== null} onClick={() => void run(
        () => copyRaster(image.current!).then(() => "Copied"), "Copy failed")}>Copy image</button>
      {copySvg && <button type="button" onClick={() => void run(copySvg, "Copy failed")}>Copy SVG</button>}
      {onDownload && <button type="button" onClick={() => void run(onDownload, "Download failed")}>Download</button>}
      {status && <span role="status">{status}</span>}
    </>}>
      <div ref={pane} className={zoom === null ? "fw-lightbox-pane" : "fw-lightbox-pane fw-lightbox-pan"}
        onClick={event => {
          const start = press.current;
          press.current = null;
          if (event.target !== event.currentTarget || (start && (!start.onPane || start.panned))) return;
          onClose();
        }}
        onPointerDown={event => {
          const { scrollLeft: left, scrollTop: top } = event.currentTarget;
          press.current = {
            x: event.clientX, y: event.clientY, left, top, panned: false,
            onPane: event.target === event.currentTarget, held: zoom !== null && event.button === 0,
          };
        }}
        onPointerMove={event => {
          const start = press.current;
          if (!start?.held) return;
          const dx = event.clientX - start.x;
          const dy = event.clientY - start.y;
          if (!start.panned) {
            if (Math.hypot(dx, dy) <= PAN_THRESHOLD_PX) return;
            start.panned = true;
            // Capture sends the click to the pane, so a plain press must not take it.
            event.currentTarget.setPointerCapture?.(event.pointerId);
          }
          event.currentTarget.scrollLeft = start.left - dx;
          event.currentTarget.scrollTop = start.top - dy;
        }}
        onPointerUp={release} onPointerCancel={release}
        onPointerLeave={() => { if (!press.current?.panned) release(); }}>
        {message !== null ? (
          <div className="fw-lightbox-error">
            <p role="alert">{message}</p>
            <button type="button" onClick={() => {
              update({ broken: false, attempt: attempt + 1 });
              onRetry?.();
            }}>Retry</button>
          </div>
        ) : src ? (
          <img ref={image} key={src + "#" + attempt} src={src} alt={alt} draggable={false} crossOrigin={MEDIA_CORS}
            className={zoom === null ? "fw-lightbox-fit" : "fw-lightbox-actual"}
            style={zoom === null ? undefined : { width: width ? width * zoom / 100 : zoom + "%" }}
            onError={() => update({ broken: true })}
            onDoubleClick={() => update({ zoom: zoom === null ? 100 : null })}
            onLoad={event => update({ width: event.currentTarget.naturalWidth, height: event.currentTarget.naturalHeight })} />
        ) : <span>Loading image…</span>}
      </div>
    </MediaModal>
  );
}
