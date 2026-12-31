// @vitest-environment jsdom
import { describe, expect, it, vi } from "vitest";
import { render, fireEvent } from "@testing-library/react";
import { renderToStaticMarkup } from "react-dom/server";
import { isSafeHttpUrl, LinkedText, RichText } from "./RichText";
import { LINK_EVENT } from "./linkTargets";
import { OrchestratorPageView } from "./components/orchestrator-page/OrchestratorPage";
import { formatEntryTimestamp, type StreamEntry } from "./components/orchestrator-page/orchestratorPageModel";

describe("isSafeHttpUrl", () => {
  it("allows http and https URLs and rejects unsafe schemes", () => {
    expect(isSafeHttpUrl("https://example.com/path?a=1")).toBe(true);
    expect(isSafeHttpUrl("http://localhost:8080/status")).toBe(true);
    expect(isSafeHttpUrl("  https://github.com/AriJaeKim/fleet-watch  ")).toBe(true);
    expect(isSafeHttpUrl("javascript:alert(1)")).toBe(false);
    expect(isSafeHttpUrl("JAVASCRIPT:alert(1)")).toBe(false);
    expect(isSafeHttpUrl("data:text/html,<script>alert(1)</script>")).toBe(false);
    expect(isSafeHttpUrl("vbscript:msgbox(1)")).toBe(false);
    expect(isSafeHttpUrl("file:///etc/passwd")).toBe(false);
    expect(isSafeHttpUrl("")).toBe(false);
  });
});

it("keeps literal trailing stars and removes only matching emphasis from links", () => {
  const text = "https://a.test/*. **https://b.test/***, *src/app.rs:42* src/a.rs:3* **/app.rs:42";
  const { container } = render(<LinkedText text={text} />);
  expect(container.textContent).toBe(text);
  expect([...container.querySelectorAll("a")].map(a => a.getAttribute("href")))
    .toEqual(["https://a.test/*", "https://b.test/*"]);
  expect([...container.querySelectorAll("button")].map(b => b.textContent))
    .toEqual(["src/app.rs:42", "**/app.rs:42"]);
});

describe.each([
  { name: "LinkedText", Renderer: LinkedText, preservesMarkdown: true },
  { name: "RichText", Renderer: RichText, preservesMarkdown: false },
])("$name emphasis and prose links", ({ Renderer, preservesMarkdown }) => {
  it.each([
    { text: "**see https://a.test/x**", label: "https://a.test/x", kind: "external" },
    { text: "*see https://a.test/x*", label: "https://a.test/x", kind: "external" },
    { text: "**Review https://github.com/o/r/pull/12**", label: "https://github.com/o/r/pull/12", kind: "pull_request" },
    { text: "**Fix BL-0018**", label: "BL-0018", kind: "backlog" },
    { text: "*check src/app.rs:42*", label: "src/app.rs:42", kind: "file" },
    { text: "**(src/app.rs:42)**", label: "src/app.rs:42", kind: "file" },
    { text: "**(https://a.test/bar)**", label: "https://a.test/bar", kind: "external" },
    { text: "**[\"https://a.test/bar\"]**", label: "https://a.test/bar", kind: "external" },
    { text: "*'src/app.rs:42'*", label: "src/app.rs:42", kind: "file" },
  ])("links $text as $kind", ({ text, label, kind }) => {
    const { container } = render(<Renderer text={text} />);
    const links = container.querySelectorAll("a, button");
    expect(links).toHaveLength(1);
    const link = links[0];
    expect(link.textContent).toBe(label);
    expect(container.textContent).toBe(preservesMarkdown ? text : text.replace(/\*/g, ""));
    if (kind === "external" || kind === "pull_request") {
      expect(link.getAttribute("href")).toBe(label);
    }
    if (kind !== "external") {
      const open = vi.fn((event: Event) => event.preventDefault());
      window.addEventListener(LINK_EVENT, open, { once: true });
      try {
        fireEvent.click(link);
        expect(open).toHaveBeenCalledWith(expect.objectContaining({ detail: expect.objectContaining({ kind }) }));
      } finally {
        window.removeEventListener(LINK_EVENT, open);
      }
    }
  });

  it("preserves literal trailing stars after emphasis and in a glob", () => {
    const text = "*see https://a.test/x* https://a.test/foo* src/glob*";
    const { container } = render(<Renderer text={text} />);
    expect(container.textContent).toBe(preservesMarkdown ? text : "see https://a.test/x https://a.test/foo* src/glob*");
    expect([...container.querySelectorAll("a, button")].map(link => link.getAttribute("href")))
      .toEqual(["https://a.test/x", "https://a.test/foo*"]);
  });

  it.each([
    { text: "*see this*—then https://a.test/foo*", hrefs: ["https://a.test/foo*"] },
    { text: "*this*—then https://a.test/foo*", hrefs: ["https://a.test/foo*"] },
    { text: "*see https://a.test/x*—then https://a.test/foo*", hrefs: ["https://a.test/x", "https://a.test/foo*"] },
    { text: "*see `src/a.rs:1`*—then https://a.test/foo*", hrefs: ["https://a.test/foo*"] },
    { text: "**see `src/a.rs:1` and https://a.test/x**", hrefs: ["https://a.test/x"] },
    { text: "**see [docs](https://a.test/d) and https://a.test/x**", hrefs: ["https://a.test/d", "https://a.test/x"] },
    { text: "**see [docs](https://a.test/d)** https://a.test/foo**", hrefs: ["https://a.test/d", "https://a.test/foo**"] },
    { text: "**see\nhttps://a.test/foo**", hrefs: ["https://a.test/foo"] },
    { text: "**see\r\nhttps://a.test/foo**", hrefs: ["https://a.test/foo"] },
    { text: "**see\n\nhttps://a.test/foo**", hrefs: ["https://a.test/foo**"] },
    { text: "- **see\n- https://a.test/foo**", hrefs: ["https://a.test/foo**"] },
  ])("carries open emphasis through $text", ({ text, hrefs }) => {
    const { container } = render(<Renderer text={text} />);
    expect([...container.querySelectorAll("a")].map(link => link.getAttribute("href"))).toEqual(hrefs);
    if (preservesMarkdown) expect(container.textContent).toBe(text);
  });
});

describe("RichText", () => {
  it("renders paragraphs, bold, italic, and inline code as React elements", () => {
    const md = [
      "First paragraph with **bold text**, *italic text*, and `inline_code`.",
      "",
      "Second paragraph.",
    ].join("\n");

    const html = renderToStaticMarkup(<RichText text={md} />);
    expect(html).toContain('<p class="fw-rt-p">');
    expect(html).toContain('<strong class="fw-rt-strong">bold text</strong>');
    expect(html).toContain('<em class="fw-rt-em">italic text</em>');
    expect(html).toContain('<code class="fw-rt-code">inline_code</code>');
    expect((html.match(/<p class="fw-rt-p">/g) ?? []).length).toBe(2);
  });

  it("renders headings (#, ##, ###), bullet lists, and numbered lists", () => {
    const md = [
      "# Top Heading",
      "## Section Heading",
      "### Subheading",
      "",
      "- Bullet one",
      "* Bullet **two**",
      "",
      "1. First step",
      "2. Second `step`",
    ].join("\n");

    const html = renderToStaticMarkup(<RichText text={md} />);
    expect(html).toContain('<h1 class="fw-rt-h1">Top Heading</h1>');
    expect(html).toContain('<h2 class="fw-rt-h2">Section Heading</h2>');
    expect(html).toContain('<h3 class="fw-rt-h3">Subheading</h3>');
    expect(html).toContain('<ul class="fw-rt-ul">');
    expect(html).toContain('<li class="fw-rt-li">Bullet one</li>');
    expect(html).toContain('<li class="fw-rt-li">Bullet <strong class="fw-rt-strong">two</strong></li>');
    expect(html).toContain('<ol class="fw-rt-ol">');
    expect(html).toContain('<li class="fw-rt-li">First step</li>');
    expect(html).toContain('<li class="fw-rt-li">Second <code class="fw-rt-code">step</code></li>');
  });

  it("renders fenced code blocks without parsing inner markdown", () => {
    const md = [
      "```ts",
      "const x = **not bold**;",
      "console.log(`hi`);",
      "```",
    ].join("\n");

    const html = renderToStaticMarkup(<RichText text={md} />);
    expect(html).toContain('<pre class="fw-rt-pre" data-lang="ts">');
    expect(html).toContain('<code class="fw-rt-code-block">const x = **not bold**;\nconsole.log(`hi`);</code>');
    expect(html).not.toContain("<strong");
  });

  it("renders safe https? links with noopener noreferrer", () => {
    const md = "See [Fleet Watch](https://github.com/AriJaeKim/fleet-watch) and [local](http://localhost:3000).";
    const html = renderToStaticMarkup(<RichText text={md} />);
    expect(html).toContain('<a class="fw-rt-link" href="https://github.com/AriJaeKim/fleet-watch" target="_blank" rel="noopener noreferrer">Fleet Watch</a>');
    expect(html).toContain('<a class="fw-rt-link" href="http://localhost:3000" target="_blank" rel="noopener noreferrer">local</a>');
  });

  it("renders unsafe links and raw HTML tags as inert escaped text", () => {
    const md = [
      "Bad link: [click](javascript:alert(1)) and [data](data:text/html,<script>alert(1)</script>)",
      "",
      "Raw HTML: <script>alert(1)</script> and <img src=x onerror=alert(1)>",
    ].join("\n");

    const { container } = render(<RichText text={md} />);
    expect(container.querySelector("a")).toBeNull();
    expect(container.querySelector("script")).toBeNull();
    expect(container.querySelector("img")).toBeNull();
    expect(container.textContent).toContain("[click](javascript:alert(1))");
    expect(container.textContent).toContain("<script>alert(1)</script>");
    expect(container.textContent).toContain("<img src=x onerror=alert(1)>");
  });
});

describe("OrchestratorPage rich-text integration", () => {
  const baseProps = {
    layout: "split" as const,
    state: { status: "running" as const, model: "claude-sonnet-4-6", ctxPct: 42 },
    draft: "",
    clarify: false,
    delegateMode: "smart" as const,
    delegateStreams: 4,
    readOnly: false,
  };

  it("renders formatted assistant replies with copy footer and timestamp, while keeping user messages plain text", () => {
    const entries: StreamEntry[] = [
      { seq: 1, kind: "user", text: "Check **status** <script>x</script>" },
      {
        seq: 2,
        kind: "orchestrator",
        text: "## Summary\n\nAll **checks** passed.\n\n- `vitest` green",
        createdAt: "2026-12-08T10:15:00Z",
      },
      { seq: 3, kind: "system", text: "Connected to *daemon*." },
    ];

    const { container } = render(<OrchestratorPageView {...baseProps} entries={entries} />);

    const userEntry = container.querySelector('li[data-kind="user"]');
    expect(userEntry?.querySelector(".fw-richtext")).toBeNull();
    expect(userEntry?.querySelector("strong")).toBeNull();
    expect(userEntry?.textContent).toBe("Check **status** <script>x</script>");

    const assistantEntry = container.querySelector('li[data-kind="orchestrator"]');
    expect(assistantEntry?.querySelector(".fw-richtext")).not.toBeNull();
    expect(assistantEntry?.querySelector(".fw-rt-h2")?.textContent).toBe("Summary");
    expect(assistantEntry?.querySelector(".fw-rt-strong")?.textContent).toBe("checks");
    expect(assistantEntry?.querySelector(".fw-rt-code")?.textContent).toBe("vitest");
    expect(assistantEntry?.querySelector(".orch-copy-btn")?.textContent).toBe("Copy");
    const expectedTs = formatEntryTimestamp("2026-12-08T10:15:00Z");
    expect(assistantEntry?.querySelector(".orch-msg-time")?.textContent).toBe(expectedTs);

    const systemEntry = container.querySelector('li[data-kind="system"]');
    expect(systemEntry?.querySelector(".fw-rt-em")?.textContent).toBe("daemon");
  });

  it("skips unchanged rows while typing and updates streamed text and disclosure state", () => {
    const readText = vi.fn(() => "**start**");
    const entry: StreamEntry = { seq: 1, kind: "orchestrator", streaming: true, get text() { return readText(); } };
    const view = (e: StreamEntry, draft = "") => <OrchestratorPageView {...baseProps} draft={draft} entries={[e]} />;
    const { container, rerender } = render(view(entry));
    const toggle = container.querySelector<HTMLButtonElement>("li .reply-toggle")!;
    expect(toggle.disabled).toBe(true);
    expect(readText).toHaveBeenCalled();
    readText.mockClear();
    rerender(view(entry, "next"));
    expect(readText).not.toHaveBeenCalled();
    rerender(view({ ...entry, streaming: false, text: "**done**" }));
    expect(container.querySelector(".orch-entry strong")?.textContent).toBe("done");
    expect(toggle.disabled).toBe(false);
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(toggle);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
  });

  it("copies assistant reply text when Copy button is clicked", () => {
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, "clipboard", {
      value: { writeText },
      configurable: true,
    });

    const entries: StreamEntry[] = [
      { seq: 1, kind: "orchestrator", text: "Reply **body**" },
    ];
    const { container } = render(<OrchestratorPageView {...baseProps} entries={entries} />);
    const btn = container.querySelector(".orch-copy-btn") as HTMLButtonElement;
    expect(btn.textContent).toBe("Copy");
    fireEvent.click(btn);
    expect(writeText).toHaveBeenCalledWith("Reply **body**");
    expect(btn.textContent).toBe("Copied");
  });
});
