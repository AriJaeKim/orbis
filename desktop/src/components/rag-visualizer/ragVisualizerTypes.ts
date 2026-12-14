export type RagServerStatus = "online" | "idle" | "offline" | "unknown";

export type RagStageId = "corpus" | "index" | "retrieval" | "injection";

export type RagStageHealth = "healthy" | "idle" | "degraded" | "offline" | "unknown";

export interface RagQueryTopic {
  /** Redacted/sanitized topic tag (never raw secrets, tokens, or filesystem paths). */
  tag: string;
  /** Optional count of recent queries matching this topic tag. */
  count?: number | null;
}

export interface RagServerSnapshot {
  status: RagServerStatus;
  endpoint: string | null;
  port: number | null;
  backend: string | null;
  indexedDocs: number | null;
  indexedChunks: number | null;
  corpusUpdatedAt: string | null;
  lastQueryMs: number | null;
  hitRate: number | null;
  recentQueries: readonly (string | RagQueryTopic)[] | number | null;
}

export interface RagPipelineStage {
  id: RagStageId;
  step: 1 | 2 | 3 | 4;
  title: string;
  subtitle: string;
  health: RagStageHealth;
  healthLabel: string;
  metricLabel: string;
  metricValue: string;
}

export interface SanitizedRecentQueries {
  mode: "tags" | "count" | "unavailable";
  tags: readonly { tag: string; count: number | null }[];
  count: number | null;
}
