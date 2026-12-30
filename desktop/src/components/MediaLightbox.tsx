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

interface LightboxProps {
  src: string;
  alt: string;
  onClose: () => void;
  onDownload?: () => Promise<string> | string;
}

/** Images, including SVG, render only through <img>, so their markup never runs. */
export function MediaLightbox({ src, alt, onClose, onDownload }: LightboxProps) {
  const [actual, setActual] = useState(false);
  const [status, setStatus] = useState("");
  async function download() {
    try {
      setStatus(await onDownload!());
    } catch {
      setStatus("Download failed");
    }
  }
  return (
    <MediaModal label={alt} onClose={onClose} toolbar={<>
      <button type="button" aria-pressed={actual} onClick={() => setActual(!actual)}>Actual size</button>
      {onDownload && <button type="button" onClick={() => void download()}>Download</button>}
      {status && <span role="status">{status}</span>}
    </>}>
      <img src={src} alt={alt} className={actual ? "fw-lightbox-actual" : "fw-lightbox-fit"} />
    </MediaModal>
  );
}
