import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { OrchestratorPageView } from "../orchestrator-page/OrchestratorPage";
import type { StreamEntry } from "../orchestrator-page/orchestratorPageModel";
import { LiveChatComposerView } from "../live-chat/LiveChatComposerPanel";
import { createInitialLiveChatState } from "../live-chat/liveChatState";
import { threadMessagesToStreamEntries } from "../../prompterShell";
import type { DaemonThreadRecord } from "../../daemonApi";
import {
  formatRagTraceClipboardText,
  formatRagTraceItemLine,
  formatRagTraceSummary,
  normalizeRagTrace,
  RagTraceCard,
  type RagTraceData,
} from "./index";

const SAMPLE_TRACE: RagTraceData = {
  engine: "doc_thread",
  status: "ok",
  hits: 2,
  latencyMs: 14,
  injectedBytes: 512,
  modeLabel: "",
  stages: [],
  sources: ["thread_rag:thread:thr-42", "docs:README.md"],
  items: [
    {
      source: "thread_rag",
      kind: "decision",
      pathOrId: "thread:thr-42",
      score: 0.94,
      snippet: "Expose inline RAG trace card in Engineer and Complex modes only.",
    },
    {
      source: "docs",
      kind: "spec",
      pathOrId: "docs/rag.md",
      score: 0.81,
      snippet: "Context attaches strictly at the user-turn tail.",
    },
  ],
  retrievedContext: "engine=doc_thread\n- [thread_rag/decision] thread:thr-42 (score=0.94): Expose inline RAG trace card",
};

describe("ragTraceModel", () => {
  it("keeps the retrieval mode and measured stage times in Copy Trace", () => {
    const copy = (stage_timings?: unknown) =>
      formatRagTraceClipboardText(normalizeRagTrace({ engine: "local", status: "ok", stage_timings })!).split("\n");
    const hybrid = copy({ vector_mode: "hybrid_rrf", lexical_ms: 7, vector_ms: 3, fusion_ms: 1, total_ms: 11 });
    expect(hybrid).toContain("retrieval_mode=Hybrid RRF");
    expect(hybrid).toContain("stages: lexical 7ms · vector 3ms · fusion 1ms · total 11ms");
    const fallback = copy({ vector_mode: "lexical_fallback", vector_fallback_reason: "stage_timeout", lexical_ms: 0, vector_ms: null, total_ms: 4 });
    expect(fallback).toContain("retrieval_mode=Lexical fallback (stage timeout)");
    expect(fallback).toContain("stages: lexical 0ms · total 4ms");
    expect(copy({ vector_mode: "lexical_fallback", vector_fallback_reason: "constructor" })).toContain("retrieval_mode=Lexical fallback");
    expect(copy().join("\n")).not.toMatch(/retrieval_mode|stages:/);
  });

  it("normalizes daemon rag_trace payloads and legacy rag payloads without inventing missing fields", () => {
    const normalized = normalizeRagTrace({
      engine: "hybrid",
      status: "ok",
      hits: 1,
      latency_ms: 23,
      injected_bytes: 340,
      sources: ["symbol_index:src/web_host_routes.rs"],
      items: [
        {
          source: "symbol_index",
          kind: "fn",
          path_or_id: "src/web_host_routes.rs",
          score: 0.88,
          snippet: "build_rag_trace_payload",
        },
      ],
      retrieved_context: "engine=hybrid\n- [symbol_index/fn] src/web_host_routes.rs (score=0.88): build_rag_trace_payload",
    });
    expect(normalized).not.toBeNull();
    expect(formatRagTraceSummary(normalized!)).toBe("RAG Trace · hybrid · 1 hit · 23ms · ok");
    expect(formatRagTraceItemLine(normalized!.items[0]!)).toBe(
      "[symbol_index/fn] src/web_host_routes.rs (score=0.88) : build_rag_trace_payload",
    );

    const legacy = normalizeRagTrace(
      { rag_engine: "symbol_ast", rag_status: "empty" },
      "engine=symbol_ast",
    );
    expect(legacy).not.toBeNull();
    expect(legacy!.hits).toBeNull();
    expect(legacy!.latencyMs).toBeNull();
    expect(legacy!.injectedBytes).toBeNull();
    expect(formatRagTraceSummary(legacy!)).toBe("RAG Trace · symbol_ast · n/a hits · n/a · empty");

    expect(normalizeRagTrace(null)).toBeNull();
    expect(normalizeRagTrace({})).toBeNull();
  });

  it("formats clipboard text with metrics and retrieved items", () => {
    const text = formatRagTraceClipboardText(SAMPLE_TRACE);
    expect(text).toContain("RAG Trace · doc_thread · 2 hits · 14ms · ok");
    expect(text).toContain("injected_bytes=512");
    expect(text).toContain("[thread_rag/decision] thread:thr-42 (score=0.94) : Expose inline RAG trace card");
  });
});

describe("RagTraceCard UI", () => {
  it("renders a collapsible fw-rag-trace-card with summary pill, items, and Copy Trace button", () => {
    const html = renderToStaticMarkup(<RagTraceCard trace={SAMPLE_TRACE} />);
    expect(html).toContain('<details class="fw-rag-trace-card"');
    expect(html).toContain('data-rag-engine="doc_thread"');
    expect(html).toContain('data-rag-status="ok"');
    expect(html).toContain("RAG Trace · doc_thread · 2 hits · 14ms · ok");
    expect(html).toContain("[thread_rag/decision] thread:thr-42 (score=0.94) : Expose inline RAG trace card");
    expect(html).toContain("Copy Trace");
    expect(html).not.toContain(" open");
  });

  it("falls back cleanly to retrievedContext or factual empty state when items are absent", () => {
    const ctxOnlyHtml = renderToStaticMarkup(
      <RagTraceCard
        trace={{
          ...SAMPLE_TRACE,
          items: [],
          retrievedContext: "engine=doc_thread\n- [docs/spec] docs/rag.md",
        }}
      />,
    );
    expect(ctxOnlyHtml).toContain("fw-rag-trace-context");
    expect(ctxOnlyHtml).toContain("docs/rag.md");

    const skippedHtml = renderToStaticMarkup(
      <RagTraceCard
        trace={{
          engine: "none",
          status: "skipped",
          hits: 0,
          latencyMs: 1,
          injectedBytes: 0,
          modeLabel: "",
          stages: [],
          sources: [],
          items: [],
          retrievedContext: null,
        }}
      />,
    );
    expect(skippedHtml).toContain("No retrieved context injected (status: skipped).");
  });

  it("hides .fw-rag-trace-card in default, vibe, and unset data-mode via CSS", async () => {
    const mod = "node:fs";
    const fs = (await import(/* @vite-ignore */ mod)) as {
      readFileSync: (path: URL, encoding: "utf8") => string;
    };
    const css = fs.readFileSync(new URL("./ragTrace.css", import.meta.url), "utf8");
    expect(css).toContain(':root[data-mode="default"] .fw-rag-trace-card');
    expect(css).toContain(':root[data-mode="vibe"] .fw-rag-trace-card');
    expect(css).toContain(':root:not([data-mode]) .fw-rag-trace-card');
    expect(css).toContain("display: none !important;");
  });

  it("renders inline on OrchestratorPage and LiveChatComposerView assistant turns when real trace metadata exists", () => {
    const thread: DaemonThreadRecord = {
      id: "thr-1",
      title: "Trace Test",
      provider: "claude",
      model: "claude-sonnet-4-6",
      created_at: "2026-12-11T00:00:00Z",
      updated_at: "2026-12-11T00:00:01Z",
      messages: [
        { id: "m1", role: "user", content: "Check rag spec", created_at: "2026-12-11T00:00:00Z" },
        {
          id: "m2",
          role: "assistant",
          content: "Here is the spec summary.",
          created_at: "2026-12-11T00:00:01Z",
          metadata: {
            rag_trace: {
              engine: "doc_thread",
              status: "ok",
              hits: 1,
              latency_ms: 9,
              injected_bytes: 120,
              items: [
                {
                  source: "docs",
                  kind: "spec",
                  path_or_id: "docs/rag.md",
                  score: 0.92,
                  snippet: "Bounded tail injection",
                },
              ],
            },
          },
        },
      ],
    };

    const entries: StreamEntry[] = threadMessagesToStreamEntries(thread);
    expect(entries[0]?.ragTrace).toBeUndefined();
    expect(entries[1]?.ragTrace?.engine).toBe("doc_thread");

    const orchHtml = renderToStaticMarkup(
      <OrchestratorPageView
        layout="split"
        state={{ status: "idle", model: "claude-sonnet-4-6" }}
        entries={entries}
        draft=""
        clarify={false}
        delegateMode="smart"
        delegateStreams={4}
        readOnly={false}
      />,
    );
    expect(orchHtml).toContain("fw-rag-trace-card");
    expect(orchHtml).toContain("RAG Trace · doc_thread · 1 hit · 9ms · ok");

    const liveChatState = createInitialLiveChatState("thr-1", {
      messages: [
        {
          id: "lc-1",
          role: "assistant",
          text: "Answered with trace.",
          createdAt: "2026-12-11T00:00:01Z",
          ragTrace: SAMPLE_TRACE,
        },
      ],
    });
    const liveChatHtml = renderToStaticMarkup(
      <LiveChatComposerView state={liveChatState} dispatch={() => {}} />,
    );
    expect(liveChatHtml).toContain("fw-rag-trace-card");
    expect(liveChatHtml).toContain("RAG Trace · doc_thread · 2 hits · 14ms · ok");
  });
});
