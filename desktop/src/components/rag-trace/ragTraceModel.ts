/** Pure normalization and formatting model for inline Engineer & Complex RAG Trace cards. */

export const RAG_TRACE_COPY_FEEDBACK_MS = 1500;
export const RAG_TRACE_MAX_ITEMS = 8;
export const RAG_TRACE_MAX_SNIPPET_CHARS = 512;
export const RAG_TRACE_MAX_CONTEXT_CHARS = 4096;
export const RAG_TRACE_SCORE_DECIMALS = 2;
export const RAG_TRACE_UNKNOWN_LABEL = "n/a";

export interface RagTraceItemData {
  source: string;
  kind: string;
  pathOrId: string;
  score: number | null;
  snippet: string;
}

export interface RagTraceData {
  engine: string;
  status: string;
  hits: number | null;
  latencyMs: number | null;
  injectedBytes: number | null;
  sources: readonly string[];
  items: readonly RagTraceItemData[];
  retrievedContext: string | null;
}

type JsonObj = Record<string, unknown>;

function isObj(value: unknown): value is JsonObj {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function nonEmptyText(value: unknown): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : null;
}

function nonNegativeFinite(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : null;
}

function finiteNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function boundChars(value: string, maxChars: number): string {
  return value.length > maxChars ? value.slice(0, maxChars) : value;
}

function normalizeTraceItem(raw: unknown): RagTraceItemData | null {
  if (!isObj(raw)) return null;
  const source = nonEmptyText(raw.source) ?? "";
  const kind = nonEmptyText(raw.kind) ?? "item";
  const pathOrId = nonEmptyText(raw.path_or_id ?? raw.pathOrId ?? raw.path ?? raw.id) ?? "";
  if (!source && !pathOrId) return null;
  const score = finiteNumber(raw.score);
  const rawSnippet = typeof raw.snippet === "string" ? raw.snippet.trim() : "";
  return {
    source,
    kind,
    pathOrId,
    score,
    snippet: boundChars(rawSnippet, RAG_TRACE_MAX_SNIPPET_CHARS),
  };
}

/**
 * Normalize daemon `rag_trace` (or legacy `rag`) payloads into typed UI data.
 * Returns null when no real trace data exists; never invents missing counts or latency.
 */
export function normalizeRagTrace(
  raw: unknown,
  fallbackContextPreview?: unknown,
): RagTraceData | null {
  if (!isObj(raw)) return null;
  const engine = nonEmptyText(raw.engine ?? raw.rag_engine);
  const status = nonEmptyText(raw.status ?? raw.rag_status);
  if (!engine && !status) return null;

  const hits = nonNegativeFinite(raw.hits ?? raw.rag_hits);
  const latencyMs = nonNegativeFinite(raw.latency_ms ?? raw.latencyMs ?? raw.rag_latency_ms);
  const injectedBytes = nonNegativeFinite(raw.injected_bytes ?? raw.injectedBytes);

  const rawSources = Array.isArray(raw.sources)
    ? raw.sources
    : Array.isArray(raw.rag_sources)
      ? raw.rag_sources
      : [];
  const sources = rawSources
    .map((entry) => nonEmptyText(entry))
    .filter((entry): entry is string => entry !== null)
    .slice(0, RAG_TRACE_MAX_ITEMS);

  const rawItems = Array.isArray(raw.items) ? raw.items : [];
  const items = rawItems
    .map(normalizeTraceItem)
    .filter((entry): entry is RagTraceItemData => entry !== null)
    .slice(0, RAG_TRACE_MAX_ITEMS);

  const contextRaw = nonEmptyText(
    raw.retrieved_context ?? raw.retrievedContext ?? fallbackContextPreview,
  );
  const retrievedContext = contextRaw ? boundChars(contextRaw, RAG_TRACE_MAX_CONTEXT_CHARS) : null;

  return {
    engine: engine ?? RAG_TRACE_UNKNOWN_LABEL,
    status: status ?? RAG_TRACE_UNKNOWN_LABEL,
    hits,
    latencyMs,
    injectedBytes,
    sources,
    items,
    retrievedContext,
  };
}

export function formatRagTraceHits(hits: number | null): string {
  if (hits === null) return `${RAG_TRACE_UNKNOWN_LABEL} hits`;
  const count = Math.trunc(hits);
  return `${count} ${count === 1 ? "hit" : "hits"}`;
}

export function formatRagTraceLatency(latencyMs: number | null): string {
  if (latencyMs === null) return RAG_TRACE_UNKNOWN_LABEL;
  return `${Math.round(latencyMs)}ms`;
}

export function formatRagTraceBytes(bytes: number | null): string {
  if (bytes === null) return RAG_TRACE_UNKNOWN_LABEL;
  return `${Math.trunc(bytes)} B`;
}

export function formatRagTraceSummary(trace: RagTraceData): string {
  return [
    "RAG Trace",
    trace.engine,
    formatRagTraceHits(trace.hits),
    formatRagTraceLatency(trace.latencyMs),
    trace.status,
  ].join(" · ");
}

export function formatRagTraceItemLine(item: RagTraceItemData): string {
  const tag = `[${item.source || "rag"}/${item.kind || "item"}]`;
  const loc = item.pathOrId || RAG_TRACE_UNKNOWN_LABEL;
  const scorePart = item.score !== null ? ` (score=${item.score.toFixed(RAG_TRACE_SCORE_DECIMALS)})` : "";
  const snippetPart = item.snippet ? ` : ${item.snippet}` : "";
  return `${tag} ${loc}${scorePart}${snippetPart}`;
}

export function formatRagTraceClipboardText(trace: RagTraceData): string {
  const lines = [
    formatRagTraceSummary(trace),
    `injected_bytes=${trace.injectedBytes !== null ? Math.trunc(trace.injectedBytes) : RAG_TRACE_UNKNOWN_LABEL}`,
  ];
  if (trace.sources.length > 0) {
    lines.push(`sources=${trace.sources.join(", ")}`);
  }
  if (trace.items.length > 0) {
    lines.push("items:");
    for (const item of trace.items) {
      lines.push(`- ${formatRagTraceItemLine(item)}`);
    }
  } else if (trace.retrievedContext) {
    lines.push("retrieved_context:");
    lines.push(trace.retrievedContext);
  }
  return lines.join("\n");
}
