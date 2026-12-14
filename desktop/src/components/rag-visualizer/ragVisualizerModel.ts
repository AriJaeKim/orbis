import { UNAVAILABLE_SYMBOL, UNAVAILABLE_LABEL, isValidCount } from "./ragSanitization";
import type {
  RagServerStatus,
  RagStageId,
  RagStageHealth,
  RagServerSnapshot,
  RagPipelineStage,
} from "./ragVisualizerTypes";

export type * from "./ragVisualizerTypes";
export {
  UNAVAILABLE_SYMBOL,
  UNAVAILABLE_LABEL,
  sanitizePlainText,
  sanitizeLoopbackEndpoint,
  formatEndpointDisplay,
  formatBackendDisplay,
  sanitizeTopicTag,
  sanitizeRecentQueries,
} from "./ragSanitization";

export const RAG_EXPLAINER_HEADING = "What is the RAG Server?";
export const RAG_EXPLAINER_BODY =
  "Keeps local repo docs, code symbols, and past lessons indexed locally so agents retrieve exact context in milliseconds instead of burning tokens re-reading files.";

const STATUS_LABELS: Record<RagServerStatus, string> = {
  online: "Online",
  idle: "Idle",
  offline: "Offline",
  unknown: "Unknown",
};

const STAGE_HEALTH_LABELS: Record<RagStageHealth, string> = {
  healthy: "Healthy",
  idle: "Idle",
  degraded: "Degraded",
  offline: "Offline",
  unknown: "Unknown",
};

const HIGH_LATENCY_MS = 500;
const LOW_HIT_RATE_THRESHOLD = 0.5;

function isValidLatencyMs(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0;
}

function isValidHitRate(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 && value <= 1;
}

export function normalizeRagStatus(status: unknown): RagServerStatus {
  if (status === "online" || status === "idle" || status === "offline" || status === "unknown") {
    return status;
  }
  return "unknown";
}

export function formatStatusLabel(status: RagServerStatus | null | undefined): string {
  return STATUS_LABELS[normalizeRagStatus(status)];
}

/**
 * Format a non-negative integer count. Fail-closed: null/undefined/NaN/negative/fractional
 * always renders "—" and never fabricates 0.
 */
export function formatCount(value: number | null | undefined): string {
  if (!isValidCount(value)) {
    return UNAVAILABLE_SYMBOL;
  }
  return value.toLocaleString("en-US");
}

/**
 * Format query latency in milliseconds. Fail-closed: null/undefined/invalid -> "—".
 */
export function formatLatencyMs(value: number | null | undefined): string {
  if (!isValidLatencyMs(value)) {
    return UNAVAILABLE_SYMBOL;
  }
  if (value === 0) {
    return "0 ms";
  }
  if (value < 1) {
    return "<1 ms";
  }
  if (value < 1000) {
    return `${Math.round(value)} ms`;
  }
  return `${(value / 1000).toFixed(2)} s`;
}

/**
 * Format a hit-rate ratio in [0, 1] as a percentage. Fail-closed: null/out-of-range -> "—".
 */
export function formatHitRate(value: number | null | undefined): string {
  if (!isValidHitRate(value)) {
    return UNAVAILABLE_SYMBOL;
  }
  return `${Math.round(value * 100)}%`;
}

/**
 * Format an ISO timestamp in deterministic UTC. Fail-closed: null/invalid -> "Unavailable".
 */
export function formatCorpusUpdatedAt(value: string | null | undefined): string {
  if (typeof value !== "string" || !value.trim()) {
    return UNAVAILABLE_LABEL;
  }
  const date = new Date(value.trim());
  if (Number.isNaN(date.getTime())) {
    return UNAVAILABLE_LABEL;
  }
  const yyyy = date.getUTCFullYear();
  const mm = String(date.getUTCMonth() + 1).padStart(2, "0");
  const dd = String(date.getUTCDate()).padStart(2, "0");
  const hh = String(date.getUTCHours()).padStart(2, "0");
  const min = String(date.getUTCMinutes()).padStart(2, "0");
  return `${yyyy}-${mm}-${dd} ${hh}:${min} UTC`;
}

export function createUnavailableRagSnapshot(): RagServerSnapshot {
  return {
    status: "unknown",
    endpoint: null,
    port: null,
    backend: null,
    indexedDocs: null,
    indexedChunks: null,
    corpusUpdatedAt: null,
    lastQueryMs: null,
    hitRate: null,
    recentQueries: null,
  };
}

function makeStage(
  id: RagStageId,
  step: 1 | 2 | 3 | 4,
  title: string,
  subtitle: string,
  health: RagStageHealth,
  metricLabel: string,
  metricValue: string,
): RagPipelineStage {
  return {
    id,
    step,
    title,
    subtitle,
    health,
    healthLabel: STAGE_HEALTH_LABELS[health],
    metricLabel,
    metricValue,
  };
}

/**
 * Compute the 4 visual RAG pipeline stages and their live health badges
 * directly from a RagServerSnapshot. Fail-closed on null/unknown fields.
 */
export function computeRagPipelineStages(
  snapshot: RagServerSnapshot | null | undefined,
): readonly RagPipelineStage[] {
  const safe = snapshot ?? createUnavailableRagSnapshot();
  const status = normalizeRagStatus(safe.status);

  const docsMetric = formatCount(safe.indexedDocs);
  const chunksMetric = formatCount(safe.indexedChunks);
  const latencyMetric = formatLatencyMs(safe.lastQueryMs);
  const hitRateMetric = formatHitRate(safe.hitRate);

  if (status === "offline" || status === "unknown") {
    const sharedHealth: RagStageHealth = status === "offline" ? "offline" : "unknown";
    return [
      makeStage(
        "corpus",
        1,
        "Local Corpus",
        "Repo docs, code symbols & past lessons",
        sharedHealth,
        "Docs",
        docsMetric,
      ),
      makeStage(
        "index",
        2,
        "Embeddings / BM25 Index",
        "Vector + lexical local index",
        sharedHealth,
        "Chunks",
        chunksMetric,
      ),
      makeStage(
        "retrieval",
        3,
        "Hybrid Retrieval & Rerank",
        "Semantic + keyword fusion",
        sharedHealth,
        "Latency",
        latencyMetric,
      ),
      makeStage(
        "injection",
        4,
        "Agent Context Injection",
        "Exact snippets delivered to agents",
        sharedHealth,
        "Hit Rate",
        hitRateMetric,
      ),
    ];
  }

  const corpusHealth: RagStageHealth = !isValidCount(safe.indexedDocs)
    ? "unknown"
    : safe.indexedDocs === 0
      ? "degraded"
      : status === "idle"
        ? "idle"
        : "healthy";

  const indexHealth: RagStageHealth = !isValidCount(safe.indexedChunks)
    ? "unknown"
    : safe.indexedChunks === 0
      ? "degraded"
      : status === "idle"
        ? "idle"
        : "healthy";

  const retrievalHealth: RagStageHealth =
    status === "idle"
      ? "idle"
      : !isValidLatencyMs(safe.lastQueryMs)
        ? "unknown"
        : safe.lastQueryMs > HIGH_LATENCY_MS
          ? "degraded"
          : "healthy";

  const injectionHealth: RagStageHealth =
    status === "idle"
      ? "idle"
      : !isValidHitRate(safe.hitRate)
        ? "unknown"
        : safe.hitRate < LOW_HIT_RATE_THRESHOLD
          ? "degraded"
          : "healthy";

  return [
    makeStage(
      "corpus",
      1,
      "Local Corpus",
      "Repo docs, code symbols & past lessons",
      corpusHealth,
      "Docs",
      docsMetric,
    ),
    makeStage(
      "index",
      2,
      "Embeddings / BM25 Index",
      "Vector + lexical local index",
      indexHealth,
      "Chunks",
      chunksMetric,
    ),
    makeStage(
      "retrieval",
      3,
      "Hybrid Retrieval & Rerank",
      "Semantic + keyword fusion",
      retrievalHealth,
      "Latency",
      latencyMetric,
    ),
    makeStage(
      "injection",
      4,
      "Agent Context Injection",
      "Exact snippets delivered to agents",
      injectionHealth,
      "Hit Rate",
      hitRateMetric,
    ),
  ];
}
