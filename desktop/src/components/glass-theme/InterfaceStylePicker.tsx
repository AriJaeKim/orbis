import { useEffect, useRef, useState } from "react";
import { formatDaemonError } from "../../prompterShell";
import {
  INTERFACE_STYLE_OPTIONS,
  currentInterfaceStyle,
  loadInterfaceStyle,
  saveInterfaceStyle,
  type StoredInterfaceStyle,
} from "./interfaceStyle";

export function InterfaceStylePicker() {
  const [selected, setSelected] = useState<StoredInterfaceStyle>(currentInterfaceStyle);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const latestRequest = useRef(0);
  const mounted = useRef(true);

  // eslint-disable-next-line no-restricted-syntax -- Read saved style on mount and after reconnect
  useEffect(() => {
    let cancelled = false;
    mounted.current = true;
    const refresh = () => {
      const request = latestRequest.current;
      void loadInterfaceStyle().then((style) => {
        if (!cancelled && request === latestRequest.current) {
          setSelected(style);
          setNotice("");
        }
      });
    };
    refresh();
    window.addEventListener("online", refresh);
    return () => {
      window.removeEventListener("online", refresh);
      cancelled = true;
      mounted.current = false;
    };
  }, []);

  const choose = (style: StoredInterfaceStyle) => {
    setSelected(style);
    setNotice("");
    setError("");
    const request = ++latestRequest.current;
    const isCurrent = () => mounted.current && request === latestRequest.current;
    void saveInterfaceStyle(style).then(
      (scope) => {
        if (!isCurrent()) return;
        setNotice(scope === "daemon"
          ? "Interface style saved."
          : "Saved on this device only.");
      },
      (cause: unknown) => {
        if (isCurrent()) setError(formatDaemonError(cause, "Applied here, but the daemon did not save it."));
      },
    );
  };

  return (
    <div className="stack">
      <div role="group" aria-label="Interface style" className="fw-style-options">
        {INTERFACE_STYLE_OPTIONS.map((option) => (
          <button
            key={option.id}
            type="button"
            className="btn"
            aria-pressed={selected === option.id}
            onClick={() => choose(option.id)}
          >
            {option.label}
          </button>
        ))}
      </div>
      <p className="muted small">Gallery is Web-only. While it’s selected on Web, desktop changes stay on this device.</p>
      {notice ? <p className="muted small" role="status">{notice}</p> : null}
      {error ? <p className="muted small" role="alert">{error}</p> : null}
    </div>
  );
}
