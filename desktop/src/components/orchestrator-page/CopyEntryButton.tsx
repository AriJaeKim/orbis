import { useEffect, useRef, useState } from "react";
import { ORCHESTRATOR_PAGE_CONFIG } from "./orchestratorPageModel";

export function CopyEntryButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // eslint-disable-next-line no-restricted-syntax -- clear the copy-feedback timer on unmount.
  useEffect(() => () => {
    if (timerRef.current !== null) clearTimeout(timerRef.current);
  }, []);

  const handleCopy = () => {
    try {
      void navigator.clipboard?.writeText(text);
    } catch {
      // Clipboard may be unavailable in non-secure / headless contexts.
    }
    setCopied(true);
    if (timerRef.current !== null) clearTimeout(timerRef.current);
    timerRef.current = setTimeout(() => setCopied(false), ORCHESTRATOR_PAGE_CONFIG.copyFeedbackDurationMs);
  };

  return (
    <button
      type="button"
      className="orch-copy-btn"
      onClick={handleCopy}
      aria-label={copied ? "Copied" : "Copy reply"}
    >
      {copied ? "Copied" : "Copy"}
    </button>
  );
}
