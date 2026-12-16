import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";
import { OrchestratorPage, OrchestratorPageView } from "./OrchestratorPage";
import {
  canSend, capStream, countUnread, deriveExecutionStage, escapeAction, formatCompactThreadLabel,
  formatDelegateLabel, formatStageSummary, formatStreamsOption, isNearBottom, loadStageCollapsed,
  saveStageCollapsed, showNewChip, formatStatusPill, isReadOnly, loadDraft, pageLayout, saveDraft,
  shouldSendOnKey, ORCHESTRATOR_PAGE_CONFIG, type StreamEntry,
} from "./orchestratorPageModel";

const state = { status: "running" as const, model: "opus", ctxPct: 62 };
const base = {
  layout: "fullscreen" as const, state, entries: [] as StreamEntry[], draft: "", clarify: false,
  delegateMode: "smart" as const, delegateStreams: 4, readOnly: false,
};
function mem() {
  const m = new Map<string, string>();
  return { getItem: (k: string) => m.get(k) ?? null, setItem: (k: string, v: string) => void m.set(k, v), removeItem: (k: string) => void m.delete(k), m };
}

describe("model", () => {
  it("layout switches at breakpoint", () => {
    expect(pageLayout(720)).toBe("fullscreen");
    expect(pageLayout(721)).toBe("split");
  });
  it("status pill never shows unknown ctx as 0", () => {
    expect(formatStatusPill(state)).toBe("Running · opus · ctx 62%");
    expect(formatStatusPill({ status: "idle", model: "x" })).toContain("ctx n/a");
    expect(formatStatusPill({ status: "blocked", model: "x", ctxPct: 150 })).toContain("ctx 100%");
  });
  it("delegate label", () => {
    expect(formatDelegateLabel({ mode: "smart", streams: 4 })).toBe("Auto-Delegate: Smart · 4x");
    expect(formatDelegateLabel({ mode: "off", streams: 4 })).toBe("Auto-Delegate: Off");
  });
  it("fails closed without handler", () => {
    expect(isReadOnly(undefined)).toBe(true);
    expect(isReadOnly(async () => ({ accepted: true }))).toBe(false);
    expect(canSend("hi", true, false)).toBe(false);
    expect(canSend("  ", false, false)).toBe(false);
    expect(canSend("hi", false, true)).toBe(false);
    expect(canSend("hi", false, false)).toBe(true);
  });
  it("keys", () => {
    expect(shouldSendOnKey({ key: "Enter" })).toBe(true);
    expect(shouldSendOnKey({ key: "Enter", shiftKey: true })).toBe(false);
    expect(shouldSendOnKey({ key: "Enter", isComposing: true })).toBe(false);
  });
  it("stream cap keeps newest", () => {
    const e = Array.from({ length: 10 }, (_, i) => ({ seq: i, kind: "system" as const, text: "" }));
    expect(capStream(e, 3).map((x) => x.seq)).toEqual([7, 8, 9]);
  });
  it("draft persists and clears; storage failure is safe", () => {
    const s = mem();
    saveDraft("hello", s);
    expect(s.m.get(ORCHESTRATOR_PAGE_CONFIG.draftStorageKey)).toBe("hello");
    expect(loadDraft(s)).toBe("hello");
    saveDraft("", s);
    expect(loadDraft(s)).toBe("");
    const bad = { getItem: () => { throw new Error("x"); }, setItem: () => { throw new Error("x"); }, removeItem: () => { throw new Error("x"); } };
    expect(loadDraft(bad)).toBe("");
    expect(() => saveDraft("a", bad)).not.toThrow();
  });
});

describe("view", () => {
  it("renders sticky back, pill, stream, pinned composer with single pill row", () => {
    const html = renderToStaticMarkup(<OrchestratorPageView {...base} draft="d" entries={[
      { seq: 1, kind: "user", text: "hello" },
      { seq: 2, kind: "delegate", text: "done", agent: "TCB1", status: "ok" },
    ]} />);
    expect(html).toContain("← Back");
    expect(html).toContain("position:sticky");
    expect(html).toContain("● Running · opus · ctx 62%");
    expect(html).toContain("hello");
    expect(html).toContain("TCB1 (ok): ");
    expect(html).toContain("Clarify: OFF");
    expect(html).toContain("Auto-Delegate: Smart · 4x");
    expect(html).toContain("flex-wrap:nowrap");
    expect(html).toContain('aria-modal="true"');
    expect(html).not.toContain("Read-only: no write");
  });
  it("desktop split layout is not modal", () => {
    const html = renderToStaticMarkup(<OrchestratorPageView {...base} layout="split" />);
    expect(html).toContain('data-layout="split"');
    expect(html).not.toContain("aria-modal");
  });
  it("read-only banner and disabled controls", () => {
    const html = renderToStaticMarkup(<OrchestratorPageView {...base} readOnly draft="x" />);
    expect(html).toContain("Read-only: no write endpoint is wired");
    expect(html).toMatch(/<button[^>]*disabled[^>]*>Send<\/button>/);
  });
  it("page without handler is read-only, never sends, shows stored draft without sending", () => {
    vi.stubGlobal("sessionStorage", Object.assign(mem(), { getItem: () => "saved draft" }));
    try {
      const html = renderToStaticMarkup(<OrchestratorPage state={state} entries={[]} viewportWidthPx={390} />);
      expect(html).toContain("Read-only");
      expect(html).toContain("saved draft");
      expect(html).toContain('data-layout="fullscreen"');
    } finally {
      vi.unstubAllGlobals();
    }
  });
  it("page with handler is writable", () => {
    const onSendPrompt = vi.fn(async () => ({ accepted: true }));
    const html = renderToStaticMarkup(<OrchestratorPage state={state} entries={[]} onSendPrompt={onSendPrompt} viewportWidthPx={1280} />);
    expect(html).not.toContain("Read-only: no write");
    expect(html).toContain('data-layout="split"');
    expect(onSendPrompt).not.toHaveBeenCalled();
  });
});

describe("delegate menu", () => {
  it("is closed by default and has no menu markup", () => {
    const html = renderToStaticMarkup(<OrchestratorPageView {...base} />);
    expect(html).toContain('aria-expanded="false"');
    expect(html).not.toContain('role="menu"');
  });
  it("open: lists presets, custom workstreams and modes, marks current, sheet on fullscreen", () => {
    const html = renderToStaticMarkup(<OrchestratorPageView {...base} menuOpen />);
    expect(html).toContain('aria-expanded="true"');
    expect(html).toContain('data-presentation="sheet"');
    const streams = html.match(/<div class="orch-menu-group" role="group" aria-label="Streams">(.*?)<\/div>/)![1];
    expect([...streams.matchAll(/>([^<]+)<\/button>/g)].map((m) => m[1])).toEqual(["Auto", "2", "4", "6", "8", "Unlimited"]);
    expect(html).toMatch(/type="number"[^>]*min="1"[^>]*max="64"[^>]*step="1"/);
    expect(formatDelegateLabel({ mode: "smart", streams: 37 })).toBe("Auto-Delegate: Smart · 37x");
    expect(formatDelegateLabel({ mode: "all", streams: "unlimited" })).toBe("Auto-Delegate: All · Unlimited");
    expect(html).toMatch(/aria-checked="true"[^>]*>4</);
    expect(html).toMatch(/aria-checked="true"[^>]*>Smart</);
  });
  it("popover on split; hidden when read-only", () => {
    expect(renderToStaticMarkup(<OrchestratorPageView {...base} layout="split" menuOpen />)).toContain('data-presentation="popover"');
    expect(renderToStaticMarkup(<OrchestratorPageView {...base} readOnly menuOpen />)).not.toContain('role="menu"');
  });
  it("auto streams label", () => {
    expect(formatDelegateLabel({ mode: "smart", streams: "auto" })).toBe("Auto-Delegate: Smart · Auto");
    expect(formatStreamsOption("auto")).toBe("Auto");
    expect(formatStreamsOption(6)).toBe("6");
  });
});

describe("↓ New chip", () => {
  it("shows only when scrolled up with unread", () => {
    expect(showNewChip(false, 2)).toBe(true);
    expect(showNewChip(true, 2)).toBe(false);
    expect(showNewChip(false, 0)).toBe(false);
  });
  it("counts only newer incoming entries", () => {
    const e: StreamEntry[] = [
      { seq: 1, kind: "orchestrator", text: "" }, { seq: 2, kind: "user", text: "" },
      { seq: 3, kind: "delegate", text: "" }, { seq: 4, kind: "system", text: "" },
    ];
    expect(countUnread(e, 1)).toBe(2);
    expect(countUnread(e, 4)).toBe(0);
  });
  it("near-bottom detection", () => {
    expect(isNearBottom({ scrollTop: 952, scrollHeight: 1500, clientHeight: 500 })).toBe(true);
    expect(isNearBottom({ scrollTop: 0, scrollHeight: 1500, clientHeight: 500 })).toBe(false);
  });
  it("renders chip only when state says so", () => {
    expect(renderToStaticMarkup(<OrchestratorPageView {...base} atBottom={false} unread={3} />)).toContain("↓ New (3)");
    expect(renderToStaticMarkup(<OrchestratorPageView {...base} atBottom unread={3} />)).not.toContain("↓ New");
    expect(renderToStaticMarkup(<OrchestratorPageView {...base} atBottom={false} unread={0} />)).not.toContain("↓ New");
  });
});

describe("partial reply status", () => {
  it("renders a subtle partial badge only on partial orchestrator entries", () => {
    const html = renderToStaticMarkup(
      <OrchestratorPageView
        {...base}
        entries={[
          { seq: 1, kind: "orchestrator", text: "Complete reply" },
          { seq: 2, kind: "orchestrator", text: "Truncated reply", partial: true, finishReason: "length" },
        ]}
      />,
    );
    expect(html.match(/Partial \(token limit reached\)/g)).toHaveLength(1);
    expect(html).toContain('data-partial="true"');
  });
});

describe("Escape precedence", () => {
  it("closes menu first, then goes back", () => {
    expect(escapeAction(true)).toBe("close-menu");
    expect(escapeAction(false)).toBe("back");
  });
});

describe("compact thread labels and side-chat pills", () => {
  it("formats raw delegate agent IDs and keeps full ID in title tooltip", () => {
    const rawId = "t3del_0123456789abcdef";
    const html = renderToStaticMarkup(
      <OrchestratorPageView
        {...base}
        entries={[{ seq: 1, kind: "delegate", agent: rawId, status: "working", text: "running checks" }]}
      />,
    );
    expect(html).toContain('title="t3del_0123456789abcdef"');
    expect(html).toContain("Sub · cdef (working): ");
    expect(formatCompactThreadLabel(rawId)).toBe("Sub · cdef");
  });

  it("renders side-chat thread pills with compact labels and full title tooltips", () => {
    const syntheticMainId = `${"mcp"}:${"launch"}:0123456789abcdef0123456789abcdef`;
    const html = renderToStaticMarkup(
      <OrchestratorPageView
        {...base}
        threadPills={[
          { id: syntheticMainId, title: syntheticMainId, active: true },
          { id: "t3del_aaaa1111bbbb2222", title: "t3del_aaaa1111bbbb2222", isSubagent: true },
          { id: "t-long", title: "Very Long Mobile Chat Thread Title" },
        ]}
      />,
    );
    expect(html).toContain("Main · cdef");
    expect(html).toContain("Sub · 2222");
    expect(html).toContain("Very Long Mobile…");
    expect(html).toContain('title="Very Long Mobile Chat Thread Title"');
    expect(html).toContain('aria-selected="true"');
  });
});

describe("execution stage card and persistence", () => {
  it("persists collapsed preference and fails safely on storage errors", () => {
    const s = mem();
    expect(loadStageCollapsed(false, s)).toBe(false);
    expect(loadStageCollapsed(true, s)).toBe(true);
    saveStageCollapsed(true, s);
    expect(s.m.get(ORCHESTRATOR_PAGE_CONFIG.stageCollapsedStorageKey)).toBe("true");
    expect(loadStageCollapsed(false, s)).toBe(true);
    saveStageCollapsed(false, s);
    expect(loadStageCollapsed(true, s)).toBe(false);

    const bad = { getItem: () => { throw new Error("x"); }, setItem: () => { throw new Error("x"); }, removeItem: () => { throw new Error("x"); } };
    expect(loadStageCollapsed(true, bad)).toBe(true);
    expect(() => saveStageCollapsed(true, bad)).not.toThrow();
  });

  it("derives stage card from delegate entries and summarizes active steps", () => {
    const stage = deriveExecutionStage([
      { seq: 1, kind: "user", text: "go" },
      { seq: 2, kind: "delegate", agent: "t3del_11223344", status: "working", text: "linting" },
      { seq: 3, kind: "delegate", agent: "t3del_55667788", status: "completed", text: "built" },
    ]);
    expect(stage).not.toBeNull();
    expect(stage!.items).toHaveLength(2);
    expect(formatStageSummary(stage!.items)).toBe("1 active · 2 total");
  });

  it("renders live reply and error text above the stage card and supports collapsed/expanded states", () => {
    const stage = {
      title: "Execution Stage",
      phase: "Running",
      items: [{ id: "t3del_99aabbcc", label: "t3del_99aabbcc", status: "working", detail: "running vitest", isSubagent: true }],
    };
    const expandedHtml = renderToStaticMarkup(
      <OrchestratorPageView
        {...base}
        entries={[{ seq: 1, kind: "orchestrator", text: "Live reply body" }]}
        error="Live send error"
        executionStage={stage}
        stageCollapsed={false}
      />,
    );
    expect(expandedHtml).toContain('data-stage-collapsed="false"');
    expect(expandedHtml).toContain('aria-expanded="true"');
    expect(expandedHtml).toContain("Collapse");
    expect(expandedHtml).toContain("Sub · bbcc");
    expect(expandedHtml).toContain('title="t3del_99aabbcc"');
    expect(expandedHtml.indexOf("Live reply body")).toBeLessThan(expandedHtml.indexOf('data-stage-card="true"'));
    expect(expandedHtml.indexOf("Live send error")).toBeLessThan(expandedHtml.indexOf('data-stage-card="true"'));

    const collapsedHtml = renderToStaticMarkup(
      <OrchestratorPageView
        {...base}
        entries={[{ seq: 1, kind: "orchestrator", text: "Live reply body" }]}
        executionStage={stage}
        stageCollapsed={true}
      />,
    );
    expect(collapsedHtml).toContain('data-stage-collapsed="true"');
    expect(collapsedHtml).toContain('aria-expanded="false"');
    expect(collapsedHtml).toContain("Expand");
    expect(collapsedHtml).not.toContain("running vitest");
  });
});
