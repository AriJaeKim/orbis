import { Fragment } from "react";
import {
  RAG_EXPLAINER_BODY,
  RAG_EXPLAINER_HEADING,
  UNAVAILABLE_SYMBOL,
  computeRagPipelineStages,
  createUnavailableRagSnapshot,
  formatBackendDisplay,
  formatCorpusUpdatedAt,
  formatCount,
  formatEndpointDisplay,
  formatHitRate,
  formatLatencyMs,
  formatStatusLabel,
  normalizeRagStatus,
  sanitizeRecentQueries,
  type RagPipelineStage,
  type RagServerSnapshot,
} from "./ragVisualizerModel";
import "./ragVisualizer.css";

export interface RagVisualizerPanelProps {
  snapshot?: RagServerSnapshot | null;
  className?: string;
}

function StageArrow({ active }: { active: boolean }) {
  return (
    <div className={`rag-viz-arrow${active ? " rag-viz-arrow-active" : ""}`} aria-hidden="true">
      <svg
        className="rag-viz-arrow-svg"
        viewBox="0 0 36 20"
        width="36"
        height="20"
        focusable="false"
      >
        <line x1="2" y1="10" x2="26" y2="10" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
        <polyline
          points="21,4 29,10 21,16"
          fill="none"
          stroke="currentColor"
          strokeWidth="2"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    </div>
  );
}

function StageCard({ stage }: { stage: RagPipelineStage }) {
  return (
    <li
      className={`rag-viz-stage rag-viz-stage-${stage.health}`}
      data-stage-id={stage.id}
      data-stage-health={stage.health}
    >
      <div className="rag-viz-stage-top">
        <span className="rag-viz-stage-step" aria-hidden="true">
          {stage.step}
        </span>
        <span className={`rag-viz-badge rag-viz-badge-${stage.health}`}>
          {stage.healthLabel}
        </span>
      </div>
      <h4 className="rag-viz-stage-title">
        {stage.step}. {stage.title}
      </h4>
      <p className="rag-viz-stage-subtitle">{stage.subtitle}</p>
      <div className="rag-viz-stage-metric">
        <span className="rag-viz-stage-metric-label">{stage.metricLabel}</span>
        <span className="rag-viz-stage-metric-value">{stage.metricValue}</span>
      </div>
    </li>
  );
}

export function RagVisualizerPanel({ snapshot, className }: RagVisualizerPanelProps) {
  const resolved = snapshot ?? createUnavailableRagSnapshot();
  const status = normalizeRagStatus(resolved.status);
  const statusLabel = formatStatusLabel(status);
  const endpointDisplay = formatEndpointDisplay(resolved.endpoint, resolved.port);
  const backendDisplay = formatBackendDisplay(resolved.backend);
  const indexedDocsDisplay = formatCount(resolved.indexedDocs);
  const indexedChunksDisplay = formatCount(resolved.indexedChunks);
  const latencyDisplay = formatLatencyMs(resolved.lastQueryMs);
  const hitRateDisplay = formatHitRate(resolved.hitRate);
  const corpusUpdatedDisplay = formatCorpusUpdatedAt(resolved.corpusUpdatedAt);
  const recentQueries = sanitizeRecentQueries(resolved.recentQueries);
  const stages = computeRagPipelineStages(resolved);

  const rootClassName = className ? `rag-viz-root ${className}` : "rag-viz-root";

  return (
    <section
      className={rootClassName}
      aria-label="RAG Server Visualizer"
      data-rag-status={status}
    >
      <header className="rag-viz-header">
        <div className="rag-viz-title-group">
          <h2 className="rag-viz-title">RAG Server Visualizer</h2>
          <span className={`rag-viz-status-pill rag-viz-status-${status}`}>
            <span className="rag-viz-status-dot" aria-hidden="true" />
            {statusLabel}
          </span>
        </div>
        <div className="rag-viz-meta-pills">
          <span className="rag-viz-meta-pill" data-rag-field="endpoint">
            <span className="rag-viz-meta-key">Endpoint</span>
            <span className="rag-viz-meta-val">{endpointDisplay}</span>
          </span>
          <span className="rag-viz-meta-pill" data-rag-field="backend">
            <span className="rag-viz-meta-key">Backend</span>
            <span className="rag-viz-meta-val">{backendDisplay}</span>
          </span>
        </div>
      </header>

      <aside className="rag-viz-explainer" aria-label={RAG_EXPLAINER_HEADING}>
        <div className="rag-viz-explainer-icon" aria-hidden="true">
          <svg viewBox="0 0 24 24" width="18" height="18" focusable="false">
            <circle cx="12" cy="12" r="9" fill="none" stroke="currentColor" strokeWidth="1.8" />
            <line x1="12" y1="10" x2="12" y2="16" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" />
            <circle cx="12" cy="7" r="1.1" fill="currentColor" />
          </svg>
        </div>
        <div className="rag-viz-explainer-copy">
          <h3 className="rag-viz-explainer-title">{RAG_EXPLAINER_HEADING}</h3>
          <p className="rag-viz-explainer-body">{RAG_EXPLAINER_BODY}</p>
        </div>
      </aside>

      <div className="rag-viz-metrics" role="group" aria-label="RAG Server Live Metrics">
        <div className="rag-viz-metric-card" data-rag-metric="status">
          <span className="rag-viz-metric-label">Status</span>
          <span className={`rag-viz-metric-value rag-viz-metric-status-${status}`}>
            {statusLabel}
          </span>
        </div>
        <div className="rag-viz-metric-card" data-rag-metric="indexedDocs">
          <span className="rag-viz-metric-label">Indexed Docs</span>
          <span className="rag-viz-metric-value">{indexedDocsDisplay}</span>
        </div>
        <div className="rag-viz-metric-card" data-rag-metric="indexedChunks">
          <span className="rag-viz-metric-label">Chunks</span>
          <span className="rag-viz-metric-value">{indexedChunksDisplay}</span>
        </div>
        <div className="rag-viz-metric-card" data-rag-metric="lastQueryMs">
          <span className="rag-viz-metric-label">Last Query Latency</span>
          <span className="rag-viz-metric-value">{latencyDisplay}</span>
        </div>
        <div className="rag-viz-metric-card" data-rag-metric="hitRate">
          <span className="rag-viz-metric-label">Hit Rate</span>
          <span className="rag-viz-metric-value">{hitRateDisplay}</span>
        </div>
      </div>

      <div className="rag-viz-pipeline-wrap" aria-label="RAG Retrieval Pipeline">
        <div className="rag-viz-pipeline-head">
          <h3 className="rag-viz-section-title">Retrieval Pipeline</h3>
          <span className="rag-viz-pipeline-caption">
            Local corpus to agent context flow
          </span>
        </div>
        <ol className="rag-viz-pipeline">
          {stages.map((stage, index) => (
            <Fragment key={stage.id}>
              <StageCard stage={stage} />
              {index < stages.length - 1 ? (
                <li className="rag-viz-arrow-item" aria-hidden="true">
                  <StageArrow active={status === "online" && stage.health === "healthy"} />
                </li>
              ) : null}
            </Fragment>
          ))}
        </ol>
      </div>

      <footer className="rag-viz-footer">
        <div className="rag-viz-footer-item" data-rag-field="corpusUpdatedAt">
          <span className="rag-viz-footer-label">Corpus Updated</span>
          <span className="rag-viz-footer-value">{corpusUpdatedDisplay}</span>
        </div>
        <div className="rag-viz-footer-item" data-rag-field="recentQueries">
          <span className="rag-viz-footer-label">Recent Query Topics</span>
          {recentQueries.mode === "tags" ? (
            <ul className="rag-viz-topic-list">
              {recentQueries.tags.map((item) => (
                <li key={item.tag} className="rag-viz-topic-chip">
                  <span>{item.tag}</span>
                  {item.count !== null ? (
                    <span className="rag-viz-topic-count">{formatCount(item.count)}</span>
                  ) : null}
                </li>
              ))}
            </ul>
          ) : recentQueries.mode === "count" ? (
            <span className="rag-viz-footer-value">
              {formatCount(recentQueries.count)} recent
            </span>
          ) : (
            <span className="rag-viz-footer-value">{UNAVAILABLE_SYMBOL}</span>
          )}
        </div>
      </footer>
    </section>
  );
}
