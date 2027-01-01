import { useEffect, useRef, useState } from "react";
import "./ragTrace.css";
import {
  formatRagTraceBytes,
  formatRagTraceClipboardText,
  formatRagTraceHits,
  formatRagTraceItemLine,
  formatRagTraceLatency,
  formatRagTraceSummary,
  RAG_TRACE_COPY_FEEDBACK_MS,
  type RagTraceData,
} from "./ragTraceModel";

export interface RagTraceCardProps {
  trace: RagTraceData;
}

export function RagTraceCard({ trace }: RagTraceCardProps) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // eslint-disable-next-line no-restricted-syntax -- clear the copy-feedback timer on unmount.
  useEffect(() => () => {
    if (timerRef.current !== null) clearTimeout(timerRef.current);
  }, []);

  const summaryText = formatRagTraceSummary(trace);

  const handleCopy = () => {
    const text = formatRagTraceClipboardText(trace);
    try {
      void navigator.clipboard?.writeText(text);
    } catch {
      // Clipboard may be unavailable in non-secure / headless contexts.
    }
    setCopied(true);
    if (timerRef.current !== null) clearTimeout(timerRef.current);
    timerRef.current = setTimeout(() => setCopied(false), RAG_TRACE_COPY_FEEDBACK_MS);
  };

  return (
    <details
      className="fw-rag-trace-card"
      data-rag-engine={trace.engine}
      data-rag-status={trace.status}
    >
      <summary className="fw-rag-trace-summary">
        <span className="fw-rag-trace-pill">
          <span className="fw-rag-trace-dot" aria-hidden="true" />
          <span>{summaryText}</span>
        </span>
      </summary>
      <div className="fw-rag-trace-body">
        <div className="fw-rag-trace-meta-row">
          <div className="fw-rag-trace-metrics">
            <span className="fw-rag-trace-chip">engine: {trace.engine}</span>
            <span className="fw-rag-trace-chip">status: {trace.status}</span>
            <span className="fw-rag-trace-chip">{formatRagTraceHits(trace.hits)}</span>
            <span className="fw-rag-trace-chip">latency: {formatRagTraceLatency(trace.latencyMs)}</span>
            <span className="fw-rag-trace-chip">injected: {formatRagTraceBytes(trace.injectedBytes)}</span>
          </div>
          <button
            type="button"
            className="fw-rag-trace-copy"
            onClick={handleCopy}
            aria-label={copied ? "Copied RAG trace" : "Copy RAG trace"}
          >
            {copied ? "Copied" : "Copy Trace"}
          </button>
        </div>

        {trace.items.length > 0 ? (
          <ul className="fw-rag-trace-items" aria-label="Retrieved RAG items">
            {trace.items.map((item, idx) => (
              <li
                key={`${item.source}:${item.pathOrId}:${idx}`}
                className="fw-rag-trace-item"
              >
                {formatRagTraceItemLine(item)}
              </li>
            ))}
          </ul>
        ) : trace.retrievedContext ? (
          <pre className="fw-rag-trace-context">{trace.retrievedContext}</pre>
        ) : (
          <div className="fw-rag-trace-empty">
            No retrieved context injected (status: {trace.status}).
          </div>
        )}
      </div>
    </details>
  );
}
