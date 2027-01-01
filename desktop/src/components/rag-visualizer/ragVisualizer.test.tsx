import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import {
  RAG_EXPLAINER_BODY,
  RAG_EXPLAINER_HEADING,
  UNAVAILABLE_LABEL,
  UNAVAILABLE_SYMBOL,
  computeRagPipelineStages,
  createUnavailableRagSnapshot,
  formatBackendDisplay,
  formatCorpusUpdatedAt,
  formatCount,
  formatEndpointDisplay,
  formatHitRate,
  formatLatencyMs,
  sanitizeLoopbackEndpoint,
  sanitizePlainText,
  sanitizeRecentQueries,
  sanitizeTopicTag,
  type RagServerSnapshot,
} from "./ragVisualizerModel";
import { RagVisualizerPanel } from "./RagVisualizerPanel";

const ONLINE_SNAPSHOT: RagServerSnapshot = {
  status: "online",
  endpoint: "http://127.0.0.1:8765",
  port: 8765,
  backend: "sqlite-fts5 + local-bge",
  indexedDocs: 412,
  indexedChunks: 6840,
  corpusUpdatedAt: "2026-12-07T09:15:00Z",
  lastQueryMs: 18,
  hitRate: 0.89,
  recentQueries: [
    { tag: "orbit-layout", count: 5 },
    { tag: "gate-queue", count: 3 },
  ],
};

describe("ragVisualizerModel", () => {
  it("formats null and invalid numeric metrics fail-closed without fabricating 0", () => {
    expect(formatCount(null)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatCount(undefined)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatCount(Number.NaN)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatCount(-5)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatCount(0.4)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatCount(12.9)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatCount(Number.MAX_SAFE_INTEGER + 1)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatCount(0)).toBe("0");
    expect(formatCount(1250)).toBe("1,250");

    expect(formatLatencyMs(null)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatLatencyMs(undefined)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatLatencyMs(-1)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatLatencyMs(0)).toBe("0 ms");
    expect(formatLatencyMs(0.4)).toBe("<1 ms");
    expect(formatLatencyMs(24.6)).toBe("25 ms");
    expect(formatLatencyMs(1450)).toBe("1.45 s");

    expect(formatHitRate(null)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatHitRate(undefined)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatHitRate(-0.1)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatHitRate(1.2)).toBe(UNAVAILABLE_SYMBOL);
    expect(formatHitRate(0)).toBe("0%");
    expect(formatHitRate(0.876)).toBe("88%");

    expect(formatCorpusUpdatedAt(null)).toBe(UNAVAILABLE_LABEL);
    expect(formatCorpusUpdatedAt("not-a-date")).toBe(UNAVAILABLE_LABEL);
    expect(formatCorpusUpdatedAt("2026-12-07T09:15:00Z")).toBe("2026-12-07 09:15 UTC");
  });

  it("enforces loopback-only endpoint sanitization and strips unsafe inputs", () => {
    expect(sanitizeLoopbackEndpoint("http://127.0.0.1:8765")).toBe("http://127.0.0.1:8765");
    expect(sanitizeLoopbackEndpoint("localhost:9001")).toBe("http://localhost:9001");
    expect(sanitizeLoopbackEndpoint("https://[::1]:8443/v1?token=abc")).toBe("https://[::1]:8443");
    expect(sanitizeLoopbackEndpoint(null, 8765)).toBe("http://127.0.0.1:8765");

    // Reject remote hosts, credentials, and dangerous schemes
    expect(sanitizeLoopbackEndpoint("https://example.com:8765")).toBeNull();
    expect(sanitizeLoopbackEndpoint(["http://", "192.168", ".1.42:8765"].join(""))).toBeNull();
    expect(sanitizeLoopbackEndpoint("http://user:pass@127.0.0.1:8765")).toBeNull();
    expect(sanitizeLoopbackEndpoint("javascript:alert(1)")).toBeNull();
    expect(sanitizeLoopbackEndpoint("<script>alert(1)</script>")).toBeNull();
    expect(formatEndpointDisplay("https://evil.example.com")).toBe(UNAVAILABLE_LABEL);
  });

  it("strips XSS markup and redacts raw secrets and filesystem paths from topic tags", () => {
    expect(sanitizePlainText("<script>alert('x')</script>sqlite-vec")).toBe("sqlite-vec");
    expect(formatBackendDisplay("<img src=x onerror=alert(1)>")).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay("<b>sqlite</b>")).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay("sqlite-fts5 + local-bge")).toBe("sqlite-fts5 + local-bge");
    expect(formatBackendDisplay(["Bearer ", "sk-", "1234567890abcdef"].join(""))).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay(["ghp_", "1234567890abcdef1234"].join(""))).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay(["ASIA", "0123456789ABCDEF"].join(""))).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay("api_key=supersecret")).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay("postgres://user:pass@127.0.0.1:5432/rag")).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay(["C:\\Users\\", "example", "\\rag.db"].join(""))).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay("/var/lib/rag/index.sqlite")).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay("../local/index")).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay("D:rag.db")).toBe(UNAVAILABLE_LABEL);
    expect(formatBackendDisplay("sqlite.env")).toBe(UNAVAILABLE_LABEL);

    expect(sanitizeTopicTag(["C:\\Users\\", "example", "\\Documents\\secret.env"].join(""))).toBeNull();
    expect(sanitizeTopicTag(["/Users/", "example", "/.ssh/id_rsa"].join(""))).toBeNull();
    expect(sanitizeTopicTag("src/components/rag")).toBeNull();
    expect(sanitizeTopicTag("folder\\file")).toBeNull();
    expect(sanitizeTopicTag("../secret")).toBeNull();
    expect(sanitizeTopicTag("foo..bar")).toBeNull();
    expect(sanitizeTopicTag("C:notes")).toBeNull();
    expect(sanitizeTopicTag("a.!.b")).toBeNull();
    expect(sanitizeTopicTag(".git")).toBeNull();
    expect(sanitizeTopicTag(".env")).toBeNull();
    expect(sanitizeTopicTag(".ssh")).toBeNull();
    expect(sanitizeTopicTag(["Bearer ", "sk-", "1234567890abcdef"].join(""))).toBeNull();
    expect(sanitizeTopicTag(["ghp_", "1234567890abcdef1234"].join(""))).toBeNull();
    expect(sanitizeTopicTag(["ASIA", "0123456789ABCDEF"].join(""))).toBeNull();
    expect(sanitizeTopicTag(["ghp_", "123456!7890abcdef"].join(""))).toBeNull();
    expect(sanitizeTopicTag(["sk-", "1234!5678!90ab"].join(""))).toBeNull();
    expect(sanitizeTopicTag("api_key=supersecret")).toBeNull();
    expect(sanitizeTopicTag("api_key!:supersecret")).toBeNull();
    expect(sanitizeTopicTag("<b>orbit-constellation</b>")).toBe("orbit-constellation");
    expect(sanitizeTopicTag("scope:docs")).toBe("scope:docs");

    const sanitized = sanitizeRecentQueries([
      ["C:\\Users\\", "example", "\\private\\keys.pem"].join(""),
      ["Bearer ", "sk-", "secret1234567890"].join(""),
      ["ghp_", "123456!7890abcdef"].join(""),
      "src/internal/path",
      { tag: "rag-hybrid-rank", count: 4 },
      { tag: "rag-hybrid-rank", count: 9 },
      { tag: "fractional-count-tag", count: 0.4 },
    ]);
    expect(sanitized.mode).toBe("tags");
    expect(sanitized.tags).toEqual([
      { tag: "rag-hybrid-rank", count: 4 },
      { tag: "fractional-count-tag", count: null },
    ]);

    expect(sanitizeRecentQueries(12)).toEqual({ mode: "count", tags: [], count: 12 });
    expect(sanitizeRecentQueries(0.4)).toEqual({ mode: "unavailable", tags: [], count: null });
    expect(sanitizeRecentQueries(3.7)).toEqual({ mode: "unavailable", tags: [], count: null });
    expect(sanitizeRecentQueries(null)).toEqual({ mode: "unavailable", tags: [], count: null });
  });

  it("computes 4 pipeline stages across online, idle, offline, degraded, and unavailable states", () => {
    const onlineStages = computeRagPipelineStages(ONLINE_SNAPSHOT);
    expect(onlineStages.map((s) => `${s.step}. ${s.title}`)).toEqual([
      "1. Local Corpus",
      "2. Embeddings / BM25 Index",
      "3. Hybrid Retrieval & Rerank",
      "4. Agent Context Injection",
    ]);
    expect(onlineStages.every((s) => s.health === "healthy")).toBe(true);

    const degradedOnline = computeRagPipelineStages({
      ...ONLINE_SNAPSHOT,
      indexedDocs: 0,
      indexedChunks: 0,
      lastQueryMs: 920,
      hitRate: 0.25,
    });
    expect(degradedOnline.map((s) => s.health)).toEqual([
      "degraded",
      "degraded",
      "degraded",
      "degraded",
    ]);

    const idleStages = computeRagPipelineStages({
      ...ONLINE_SNAPSHOT,
      status: "idle",
      lastQueryMs: null,
      hitRate: null,
    });
    expect(idleStages.map((s) => s.health)).toEqual(["idle", "idle", "idle", "idle"]);

    const onlineMissingTelemetry = computeRagPipelineStages({
      ...ONLINE_SNAPSHOT,
      status: "online",
      lastQueryMs: null,
      hitRate: null,
    });
    expect(onlineMissingTelemetry.map((s) => ({ id: s.id, health: s.health, label: s.healthLabel }))).toEqual([
      { id: "corpus", health: "healthy", label: "Healthy" },
      { id: "index", health: "healthy", label: "Healthy" },
      { id: "retrieval", health: "unknown", label: "Unknown" },
      { id: "injection", health: "unknown", label: "Unknown" },
    ]);

    const fractionalCountsOnline = computeRagPipelineStages({
      ...ONLINE_SNAPSHOT,
      indexedDocs: 0.4,
      indexedChunks: 1.5,
      lastQueryMs: 0.4,
    });
    expect(fractionalCountsOnline.map((s) => ({ id: s.id, health: s.health, metric: s.metricValue }))).toEqual([
      { id: "corpus", health: "unknown", metric: UNAVAILABLE_SYMBOL },
      { id: "index", health: "unknown", metric: UNAVAILABLE_SYMBOL },
      { id: "retrieval", health: "healthy", metric: "<1 ms" },
      { id: "injection", health: "healthy", metric: "89%" },
    ]);

    const offlineStages = computeRagPipelineStages({
      ...ONLINE_SNAPSHOT,
      status: "offline",
    });
    expect(offlineStages.every((s) => s.health === "offline")).toBe(true);

    const unknownStages = computeRagPipelineStages(createUnavailableRagSnapshot());
    expect(unknownStages.every((s) => s.health === "unknown")).toBe(true);
    expect(unknownStages.every((s) => s.metricValue === UNAVAILABLE_SYMBOL)).toBe(true);
  });
});

describe("RagVisualizerPanel", () => {
  it("renders the plain-English explainer banner, live metrics, and 4 pipeline stages when online", () => {
    const html = renderToStaticMarkup(<RagVisualizerPanel snapshot={ONLINE_SNAPSHOT} />);

    expect(html).toContain(RAG_EXPLAINER_HEADING);
    expect(html).toContain(RAG_EXPLAINER_BODY);
    expect(html).toContain('data-rag-status="online"');
    expect(html).toContain("http://127.0.0.1:8765");
    expect(html).toContain("sqlite-fts5 + local-bge");
    expect(html).toContain("412");
    expect(html).toContain("6,840");
    expect(html).toContain("18 ms");
    expect(html).toContain("89%");
    expect(html).toContain("1. Local Corpus");
    expect(html).toContain("2. Embeddings / BM25 Index");
    expect(html).toContain("3. Hybrid Retrieval &amp; Rerank");
    expect(html).toContain("4. Agent Context Injection");
    expect(html).toContain("orbit-layout");
    expect(html).toContain("gate-queue");
    expect(html).toContain("2026-12-07 09:15 UTC");
  });

  it("renders idle and offline states accurately", () => {
    const idleHtml = renderToStaticMarkup(
      <RagVisualizerPanel
        snapshot={{
          ...ONLINE_SNAPSHOT,
          status: "idle",
          lastQueryMs: null,
          hitRate: null,
          recentQueries: 7,
        }}
      />,
    );
    expect(idleHtml).toContain('data-rag-status="idle"');
    expect(idleHtml).toContain("Idle");
    expect(idleHtml).toContain("7 recent");
    expect(idleHtml).toContain('data-stage-health="idle"');

    const offlineHtml = renderToStaticMarkup(
      <RagVisualizerPanel
        snapshot={{
          ...ONLINE_SNAPSHOT,
          status: "offline",
        }}
      />,
    );
    expect(offlineHtml).toContain('data-rag-status="offline"');
    expect(offlineHtml).toContain("Offline");
    expect(offlineHtml).toContain('data-stage-health="offline"');
  });

  it("renders fail-closed placeholders for null/unavailable snapshots and never fabricates 0", () => {
    const html = renderToStaticMarkup(<RagVisualizerPanel snapshot={null} />);

    expect(html).toContain(RAG_EXPLAINER_HEADING);
    expect(html).toContain('data-rag-status="unknown"');
    expect(html).toContain("Unknown");
    expect(html).toContain(UNAVAILABLE_LABEL);
    expect(html).toContain('data-stage-health="unknown"');

    // Verify each numeric metric card shows "—" and never "0"
    expect(html).toMatch(/data-rag-metric="indexedDocs"[^>]*>.*?<span class="rag-viz-metric-value">—<\/span>/);
    expect(html).toMatch(/data-rag-metric="indexedChunks"[^>]*>.*?<span class="rag-viz-metric-value">—<\/span>/);
    expect(html).toMatch(/data-rag-metric="lastQueryMs"[^>]*>.*?<span class="rag-viz-metric-value">—<\/span>/);
    expect(html).toMatch(/data-rag-metric="hitRate"[^>]*>.*?<span class="rag-viz-metric-value">—<\/span>/);
  });

  it("neutralizes untrusted XSS payloads, remote endpoints, secrets, and paths in rendered HTML", () => {
    const html = renderToStaticMarkup(
      <RagVisualizerPanel
        snapshot={{
          status: "online",
          endpoint: "https://attacker.example.com:9999",
          port: null,
          backend: "<script>alert('xss')</script>bm25",
          indexedDocs: 10,
          indexedChunks: 120,
          corpusUpdatedAt: "<img src=x onerror=alert(1)>",
          lastQueryMs: 12,
          hitRate: 0.75,
          recentQueries: [
            ["C:\\Users\\", "example", "\\Documents\\secrets.txt"].join(""),
            ["Bearer ", "sk-", "live-secret-token-99999"].join(""),
            "<script>evil()</script>safe-topic",
          ],
        }}
      />,
    );

    expect(html).not.toContain("<script");
    expect(html).not.toContain("onerror");
    expect(html).not.toContain("attacker.example.com");
    expect(html).not.toContain("secrets.txt");
    expect(html).not.toContain(["sk-", "live-secret-token"].join(""));
    expect(html).not.toContain("bm25");
    expect(html).toMatch(/data-rag-field="backend"[^>]*>.*?<span class="rag-viz-meta-val">Unavailable<\/span>/);
    expect(html).toContain("safe-topic");

    const secretBackendHtml = renderToStaticMarkup(
      <RagVisualizerPanel
        snapshot={{
          ...ONLINE_SNAPSHOT,
          backend: ["C:\\Users\\", "example", "\\rag.db?token=", "ghp_", "1234567890abcdef1234"].join(""),
          lastQueryMs: null,
          hitRate: null,
          recentQueries: [["ghp_", "123456!7890abcdef"].join(""), "src/components/rag"],
        }}
      />,
    );
    expect(secretBackendHtml).not.toContain("example");
    expect(secretBackendHtml).not.toContain(["ghp_", "123456"].join(""));
    expect(secretBackendHtml).not.toContain("src/components/rag");
    expect(secretBackendHtml).toMatch(/data-rag-field="backend"[^>]*>.*?<span class="rag-viz-meta-val">Unavailable<\/span>/);
    expect(secretBackendHtml).toMatch(/data-stage-id="retrieval" data-stage-health="unknown"/);
    expect(secretBackendHtml).toMatch(/data-stage-id="injection" data-stage-health="unknown"/);
  });
});
