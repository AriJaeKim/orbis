import { act, isValidElement, StrictMode, type ReactElement, type ReactNode } from "react";
import { createRoot, type Root } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  bundleFileName,
  bundleMimeType,
  bundleText,
  CohortFeedbackModal,
  CohortFeedbackModalView,
  COHORT_FORMATS,
  COHORT_KINDS,
  COHORT_SNAPSHOT_LIMITS,
  copyBundleToClipboard,
  saveBundleToFile,
  useCohortFeedbackModal,
  type CohortFeedbackModalProps,
  type CohortFeedbackModalViewProps,
  type CohortStatus,
} from "./CohortFeedbackModal";
import { tryBuildCohortBundle, type CohortBundleResult } from "./cohortBundle";

// Fake credentials and home paths are assembled at runtime so no literal secret- or user-path-shaped string sits in the repo.
const j = (...parts: string[]): string => parts.join("");
const FAKE_KEY = j("gh", "p_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8");
const WIN_USERS = j("C:\\Us", "ers\\");
const FIXED_NOW = "2026-12-06T10:00:00.000Z";

function ok(over: { notes?: string; title?: string; kind?: "bug" | "feedback" } = {}): CohortBundleResult {
  return tryBuildCohortBundle({ kind: "bug", notes: "", generatedAt: FIXED_NOW, ...over });
}

const BLOCKED: CohortBundleResult = {
  ok: false,
  error: { code: "redaction_verification_failed", message: "blocked", categories: ["bearer", "email"] },
};

function viewProps(over: Partial<CohortFeedbackModalViewProps> = {}): CohortFeedbackModalViewProps {
  return {
    result: ok({ notes: `token ${FAKE_KEY} from me@example.com at ${WIN_USERS}Zed\\a.log` }),
    kind: "bug",
    title: "",
    notes: "",
    format: "markdown",
    capturedAt: FIXED_NOW,
    status: null,
    onKindChange: vi.fn(),
    onTitleChange: vi.fn(),
    onNotesChange: vi.fn(),
    onFormatChange: vi.fn(),
    onRefreshDiagnostics: vi.fn(),
    onCopy: vi.fn(),
    onSave: vi.fn(),
    onClose: vi.fn(),
    ...over,
  };
}

const unescapeHtml = (s: string): string =>
  s.replace(/&quot;/g, '"').replace(/&#x27;/g, "'").replace(/&lt;/g, "<").replace(/&gt;/g, ">").replace(/&amp;/g, "&");

function previewOf(html: string): string {
  const m = /<pre[^>]*data-testid="cohort-preview"[^>]*>([\s\S]*?)<\/pre>/.exec(html);
  if (!m) throw new Error("no preview in markup");
  return unescapeHtml(m[1]);
}

// Walks the (hook-free) view's element tree so handlers can be invoked without a DOM.
function walk(node: ReactNode, visit: (el: ReactElement<Record<string, unknown>>) => void): void {
  if (Array.isArray(node)) {
    node.forEach((n) => walk(n, visit));
    return;
  }
  if (!isValidElement(node)) return;
  const el = node as ReactElement<Record<string, unknown>>;
  visit(el);
  walk(el.props.children as ReactNode, visit);
}
function textOf(node: ReactNode): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  if (isValidElement(node)) return textOf((node as ReactElement<Record<string, unknown>>).props.children as ReactNode);
  return "";
}
function findButtons(tree: ReactNode): ReactElement<Record<string, unknown>>[] {
  const out: ReactElement<Record<string, unknown>>[] = [];
  walk(tree, (el) => {
    if (el.type === "button") out.push(el);
  });
  return out;
}
function button(tree: ReactNode, label: string): ReactElement<Record<string, unknown>> {
  const found = findButtons(tree).find((b) => b.props["aria-label"] === label || textOf(b.props.children as ReactNode).trim() === label);
  if (!found) throw new Error(`button not found: ${label}`);
  return found;
}
function click(tree: ReactNode, label: string): void {
  const b = button(tree, label);
  if (b.props.disabled) return;
  (b.props.onClick as () => void)();
}

let activeRoot: Root | undefined;

afterEach(async () => {
  if (activeRoot) {
    await act(() => activeRoot?.unmount());
    activeRoot = undefined;
  }
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

function mountModal(options: { strict?: boolean } = {}) {
  const doc = new EventTarget();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("document", doc);
  vi.stubGlobal("window", { document: doc, HTMLIFrameElement: class {} });
  const container = Object.assign(new EventTarget(), {
    nodeType: 1,
    tagName: "DIV",
    namespaceURI: "http://www.w3.org/1999/xhtml",
    ownerDocument: doc,
  });
  activeRoot = createRoot(container as unknown as Element);
  let view: CohortFeedbackModalViewProps | null = null;

  function Probe(props: CohortFeedbackModalProps) {
    view = useCohortFeedbackModal(props);
    return null;
  }

  return {
    render: (props: CohortFeedbackModalProps) =>
      act(() => {
        const element = <Probe {...props} />;
        activeRoot!.render(options.strict ? <StrictMode>{element}</StrictMode> : element);
      }),
    get view(): CohortFeedbackModalViewProps | null {
      return view;
    },
    html(): string {
      if (!view) return "";
      return renderToStaticMarkup(<CohortFeedbackModalView {...view} />);
    },
    preview(): string {
      return previewOf(this.html());
    },
  };
}

describe("CohortFeedbackModalView: structure and accessibility", () => {
  it("renders an accessible modal dialog with labelled controls", () => {
    const html = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps()} />);
    expect(html).toContain('role="dialog"');
    expect(html).toContain('aria-modal="true"');
    expect(html).toContain('aria-labelledby="cf-title"');
    expect(html).toContain('aria-describedby="cf-sub"');
    expect(html).toContain('id="cf-title"');
    expect(html).toContain('id="cf-sub"');
    expect(html).toContain('aria-label="Close feedback"');
    expect(html).toContain('aria-label="Report title"');
    expect(html).toContain('aria-label="Report notes"');
    expect(html).toContain('role="radiogroup" aria-label="Report type"');
    expect(html).toContain('role="radiogroup" aria-label="Report format"');
    expect(html).toContain('role="status"');
    expect(html).toContain('data-testid="cohort-captured-at"');
    expect(html).toContain(FIXED_NOW);
    expect(html).toContain("Refresh diagnostics");
    expect(html).toContain("Local only");
    expect(html).toMatch(/Nothing is uploaded/);
  });

  it("marks the selected report kind and format with aria-checked", () => {
    const html = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ kind: "feedback", format: "json" })} />);
    expect(html).toMatch(/role="radio" aria-checked="true" class="btn cf-choice is-selected">Feedback</);
    expect(html).toMatch(/role="radio" aria-checked="false" class="btn cf-choice">Bug report</);
    expect(html).toMatch(/role="radio" aria-checked="true" class="btn cf-choice is-selected">JSON</);
    expect(html).toMatch(/role="radio" aria-checked="false" class="btn cf-choice">Markdown</);
  });

  it("makes the preview focusable and labelled so keyboard users can scroll it", () => {
    const html = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps()} />);
    expect(html).toMatch(/<pre[^>]*tabindex="0"/);
    expect(html).toMatch(/<pre[^>]*aria-labelledby="cf-preview-label"/);
    expect(html).toContain('id="cf-preview-label"');
  });

  it("reflects controlled title and notes values", () => {
    const html = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ title: "Hello", notes: "World notes" })} />);
    expect(html).toContain('value="Hello"');
    expect(html).toContain("World notes</textarea>");
  });

  it("offers exactly the two local report kinds and two formats", () => {
    expect(COHORT_KINDS.map((k) => k.id)).toEqual(["feedback", "bug"]);
    expect(COHORT_FORMATS.map((f) => f.id)).toEqual(["markdown", "json"]);
  });
});

describe("CohortFeedbackModalView: preview", () => {
  it("previews the exact redacted Markdown that will be copied", () => {
    const result = ok({ notes: `token ${FAKE_KEY} from me@example.com at ${WIN_USERS}Zed\\a.log` });
    if (!result.ok) throw new Error("expected ok");
    const html = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ result })} />);
    expect(previewOf(html)).toBe(result.bundle.markdown);
    expect(previewOf(html)).not.toContain(FAKE_KEY);
    expect(previewOf(html)).not.toContain("me@example.com");
    expect(previewOf(html)).not.toMatch(/Zed/);
    expect(previewOf(html)).toContain("[REDACTED:");
  });

  it("previews the exact redacted JSON when JSON is selected", () => {
    const result = ok({ notes: `token ${FAKE_KEY}` });
    if (!result.ok) throw new Error("expected ok");
    const html = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ result, format: "json" })} />);
    const shown = previewOf(html);
    expect(shown).toBe(result.bundle.json);
    expect(() => JSON.parse(shown)).not.toThrow();
    expect(shown).not.toContain(FAKE_KEY);
  });

  it("shows the redaction count, singular and plural", () => {
    const none = ok({ notes: "plain note" });
    const noneHtml = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ result: none })} />);
    expect(noneHtml).toContain("No sensitive items were found");

    const one = ok({ notes: `key ${FAKE_KEY}` });
    if (!one.ok) throw new Error("expected ok");
    expect(one.bundle.redactions.total).toBe(1);
    expect(renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ result: one })} />)).toContain("1 item redacted");

    const many = ok({ notes: `key ${FAKE_KEY} and me@example.com` });
    if (!many.ok) throw new Error("expected ok");
    expect(many.bundle.redactions.total).toBeGreaterThan(1);
    expect(renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ result: many })} />)).toMatch(/\d+ items redacted/);
  });

  it("escapes markup in the preview instead of injecting it", () => {
    const result = ok({ notes: "<script>alert(1)</script> & more" });
    if (!result.ok) throw new Error("expected ok");
    const html = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ result })} />);
    expect(html).not.toContain("<script>alert(1)</script>");
    expect(previewOf(html)).toBe(result.bundle.markdown);
  });
});

describe("CohortFeedbackModalView: fail closed", () => {
  it("replaces the preview with an alert and disables copy and save", () => {
    const html = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ result: BLOCKED })} />);
    expect(html).toContain('role="alert"');
    expect(html).toContain("Report blocked.");
    expect(html).toContain("(bearer, email)");
    expect(html).not.toContain('data-testid="cohort-preview"');
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);
  });

  it("does not invoke copy or save handlers while blocked", () => {
    const props = viewProps({ result: BLOCKED });
    const tree = CohortFeedbackModalView(props);
    click(tree, "Copy to clipboard");
    click(tree, "Save as file");
    expect(props.onCopy).not.toHaveBeenCalled();
    expect(props.onSave).not.toHaveBeenCalled();
  });

  it("omits the category list when there are none (invalid input)", () => {
    const invalid: CohortBundleResult = { ok: false, error: { code: "invalid_input", message: "x", categories: [] } };
    const html = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ result: invalid })} />);
    expect(html).toContain("Report blocked.");
    expect(html).not.toMatch(/clean\s*\(/);
  });

  it("enables copy and save when the report verified", () => {
    const html = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps()} />);
    expect(html).not.toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);
    expect(html).not.toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);
  });
});

describe("CohortFeedbackModalView: interactions", () => {
  it("wires copy, save, refresh diagnostics and close buttons", () => {
    const props = viewProps();
    const tree = CohortFeedbackModalView(props);
    click(tree, "Copy to clipboard");
    click(tree, "Save as file");
    click(tree, "Refresh diagnostics");
    click(tree, "Close feedback");
    expect(props.onCopy).toHaveBeenCalledTimes(1);
    expect(props.onSave).toHaveBeenCalledTimes(1);
    expect(props.onRefreshDiagnostics).toHaveBeenCalledTimes(1);
    expect(props.onClose).toHaveBeenCalledTimes(1);
  });

  it("changes report kind and format through the radio buttons", () => {
    const props = viewProps();
    const tree = CohortFeedbackModalView(props);
    click(tree, "Feedback");
    click(tree, "Bug report");
    click(tree, "JSON");
    click(tree, "Markdown");
    expect(props.onKindChange).toHaveBeenNthCalledWith(1, "feedback");
    expect(props.onKindChange).toHaveBeenNthCalledWith(2, "bug");
    expect(props.onFormatChange).toHaveBeenNthCalledWith(1, "json");
    expect(props.onFormatChange).toHaveBeenNthCalledWith(2, "markdown");
  });

  it("forwards title and notes edits", () => {
    const props = viewProps();
    const tree = CohortFeedbackModalView(props);
    const fields: Record<string, ReactElement<Record<string, unknown>>> = {};
    walk(tree, (el) => {
      const label = el.props["aria-label"];
      if ((el.type === "input" || el.type === "textarea") && typeof label === "string") fields[label] = el;
    });
    (fields["Report title"].props.onChange as (e: unknown) => void)({ target: { value: "T" } });
    (fields["Report notes"].props.onChange as (e: unknown) => void)({ target: { value: "N" } });
    expect(props.onTitleChange).toHaveBeenCalledWith("T");
    expect(props.onNotesChange).toHaveBeenCalledWith("N");
    expect(fields["Report title"].props.maxLength).toBe(200);
  });

  it("shows ok and error status messages with distinct classes", () => {
    const okStatus: CohortStatus = { tone: "ok", message: "Copied it." };
    const errStatus: CohortStatus = { tone: "error", message: "Nope." };
    const okHtml = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ status: okStatus })} />);
    const errHtml = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ status: errStatus })} />);
    expect(okHtml).toMatch(/class="cf-status-ok">Copied it\./);
    expect(errHtml).toMatch(/class="cf-status-err">Nope\./);
    expect(okHtml).toContain('aria-live="polite"');
  });
});

describe("bundle helpers", () => {
  it("selects text, file name and MIME type per format", () => {
    const r = ok({ notes: "n" });
    if (!r.ok) throw new Error("expected ok");
    expect(bundleText(r.bundle, "markdown")).toBe(r.bundle.markdown);
    expect(bundleText(r.bundle, "json")).toBe(r.bundle.json);
    expect(bundleFileName(r.bundle, "markdown")).toBe(r.bundle.markdownFileName);
    expect(bundleFileName(r.bundle, "json")).toBe(r.bundle.jsonFileName);
    expect(bundleFileName(r.bundle, "markdown")).toMatch(/\.md$/);
    expect(bundleFileName(r.bundle, "json")).toMatch(/\.json$/);
    expect(bundleMimeType("markdown")).toBe("text/markdown");
    expect(bundleMimeType("json")).toBe("application/json");
  });
});

describe("copyBundleToClipboard", () => {
  it("writes exactly the previewed text and reports success", async () => {
    const r = ok({ notes: `key ${FAKE_KEY}` });
    if (!r.ok) throw new Error("expected ok");
    const writeText = vi.fn().mockResolvedValue(undefined);
    const status = await copyBundleToClipboard(r.bundle.markdown, { writeText });
    expect(writeText).toHaveBeenCalledTimes(1);
    expect(writeText).toHaveBeenCalledWith(r.bundle.markdown);
    expect(writeText.mock.calls[0][0]).not.toContain(FAKE_KEY);
    expect(status.tone).toBe("ok");
  });

  it("refuses to copy text that still contains sensitive data (last gate)", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    const status = await copyBundleToClipboard(`leak ${FAKE_KEY}`, { writeText });
    expect(writeText).not.toHaveBeenCalled();
    expect(status.tone).toBe("error");
    expect(status.message).toMatch(/privacy check/);
    expect(status.message).not.toContain(FAKE_KEY);
  });

  it("refuses to copy empty text", async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    expect((await copyBundleToClipboard("", { writeText })).tone).toBe("error");
    expect(writeText).not.toHaveBeenCalled();
  });

  it("reports a manual-copy hint when the clipboard rejects or is missing", async () => {
    const rejecting = await copyBundleToClipboard("safe text", { writeText: () => Promise.reject(new Error("denied")) });
    expect(rejecting.tone).toBe("error");
    expect(rejecting.message).toMatch(/manually/);
    expect((await copyBundleToClipboard("safe text", null)).tone).toBe("error");
    expect((await copyBundleToClipboard("safe text", undefined)).tone).toBe("error");
  });
});

describe("saveBundleToFile", () => {
  it("passes the file name, MIME type and exact text to the local download function", () => {
    const r = ok({ notes: `key ${FAKE_KEY}` });
    if (!r.ok) throw new Error("expected ok");
    const download = vi.fn();
    const status = saveBundleToFile(r.bundle.jsonFileName, "application/json", r.bundle.json, download);
    expect(download).toHaveBeenCalledWith(r.bundle.jsonFileName, "application/json", r.bundle.json);
    expect(status.tone).toBe("ok");
    expect(status.message).toContain(r.bundle.jsonFileName);
  });

  it("refuses to save text that still contains sensitive data", () => {
    const download = vi.fn();
    const status = saveBundleToFile("x.md", "text/markdown", `leak ${FAKE_KEY}`, download);
    expect(download).not.toHaveBeenCalled();
    expect(status.tone).toBe("error");
  });

  it("reports an error when the download function throws", () => {
    const status = saveBundleToFile("x.md", "text/markdown", "safe", () => {
      throw new Error("blocked");
    });
    expect(status.tone).toBe("error");
    expect(status.message).toMatch(/Copy the preview text/);
  });

  it("allows copying and saving verified JSON and Markdown bundles containing relative Windows paths", async () => {
    const stack = `Error: boom\n    at render (src\\components\\App.tsx:12:3)\n${"a".repeat(31)}`;
    const r = tryBuildCohortBundle({
      kind: "bug",
      notes: stack,
      appState: { trace: "at src\\components\\App.tsx:1:1", stack },
      generatedAt: FIXED_NOW,
    });
    expect(r.ok).toBe(true);
    if (!r.ok) throw new Error("expected ok");

    const writeText = vi.fn().mockResolvedValue(undefined);
    const download = vi.fn();
    expect((await copyBundleToClipboard(r.bundle.json, { writeText })).tone).toBe("ok");
    expect(writeText).toHaveBeenLastCalledWith(r.bundle.json);
    expect(saveBundleToFile(r.bundle.jsonFileName, "application/json", r.bundle.json, download).tone).toBe("ok");
    expect(download).toHaveBeenLastCalledWith(r.bundle.jsonFileName, "application/json", r.bundle.json);

    expect((await copyBundleToClipboard(r.bundle.markdown, { writeText })).tone).toBe("ok");
    expect(saveBundleToFile(r.bundle.markdownFileName, "text/markdown", r.bundle.markdown, download).tone).toBe("ok");

    // Raw leaked JSON is still blocked by the export guard.
    expect((await copyBundleToClipboard(JSON.stringify({ password: "leaked secret" }), { writeText })).tone).toBe("error");
    expect(saveBundleToFile("bad.json", "application/json", JSON.stringify({ key: FAKE_KEY }), download).tone).toBe("error");
  });
});

describe("CohortFeedbackModal container", () => {
  it("renders nothing while closed", () => {
    expect(renderToStaticMarkup(<CohortFeedbackModal open={false} onClose={() => undefined} />)).toBe("");
  });

  it("renders a redacted preview of sanitized app state when open, using the injected clock", () => {
    const html = renderToStaticMarkup(
      <CohortFeedbackModal
        open
        onClose={() => undefined}
        now={() => FIXED_NOW}
        appState={{ version: "1.2.3", lastError: `failed using ${FAKE_KEY}`, apiToken: "zzz", homeDir: `${WIN_USERS}Zed\\app` }}
        extraSensitiveTerms={["Zed"]}
      />,
    );
    const shown = previewOf(html);
    expect(shown).toContain("1.2.3");
    expect(shown).toContain(FIXED_NOW);
    expect(shown).not.toContain(FAKE_KEY);
    expect(shown).not.toContain("zzz");
    expect(shown).not.toMatch(/Zed/);
    expect(html).toContain('role="dialog"');
  });

  it("honours initialKind", () => {
    const html = renderToStaticMarkup(<CohortFeedbackModal open onClose={() => undefined} now={() => FIXED_NOW} initialKind="feedback" />);
    expect(html).toMatch(/aria-checked="true" class="btn cf-choice is-selected">Feedback</);
  });

  it("makes no network calls while rendering or copying", async () => {
    const fetchSpy = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);
    vi.stubGlobal("XMLHttpRequest", fetchSpy);
    vi.stubGlobal("WebSocket", fetchSpy);
    renderToStaticMarkup(<CohortFeedbackModal open onClose={() => undefined} now={() => FIXED_NOW} />);
    await copyBundleToClipboard("safe", { writeText: () => Promise.resolve() });
    saveBundleToFile("a.md", "text/markdown", "safe", () => undefined);
    expect(fetchSpy).not.toHaveBeenCalled();
  });
});

describe("CohortFeedbackModal: stable diagnostics snapshot lifecycle", () => {
  it("produces zero changes to reviewed Markdown and JSON bytes across 10 live appState prop updates", async () => {
    const modal = mountModal();
    let tick = 0;
    const now = vi.fn(() => `2026-12-07T08:30:${String(tick++).padStart(2, "0")}.000Z`);
    const writeText = vi.fn().mockResolvedValue(undefined);
    const download = vi.fn();

    const initialState: Record<string, unknown> = {
      version: "2.0.0",
      tick: 0,
      metrics: { activeAgents: 1, queueDepth: 2 },
    };

    await modal.render({
      open: true,
      onClose: () => undefined,
      now,
      appState: initialState,
      clipboard: { writeText },
      download,
    });

    expect(modal.view).not.toBeNull();
    expect(now).toHaveBeenCalledTimes(1);
    const baselineCapturedAt = modal.view!.capturedAt;
    const baselineMarkdown = modal.preview();

    // Switch to JSON to record baseline JSON bytes, then back to Markdown.
    await act(() => { modal.view!.onFormatChange("json"); });
    const baselineJson = modal.preview();
    await act(() => { modal.view!.onFormatChange("markdown"); });

    // Also mutate the original object in-place to prove the snapshot is deep-cloned.
    (initialState.metrics as Record<string, unknown>).activeAgents = 999;

    // Push 10 synthetic live appState updates while the modal stays open.
    for (let i = 1; i <= 10; i++) {
      await modal.render({
        open: true,
        onClose: () => undefined,
        now,
        appState: {
          version: `2.0.${i}`,
          tick: i,
          metrics: { activeAgents: 10 + i, queueDepth: 100 + i },
          liveBanner: `update-${i}`,
        },
        clipboard: { writeText },
        download,
      });

      expect(modal.view!.capturedAt).toBe(baselineCapturedAt);
      expect(modal.preview()).toBe(baselineMarkdown);
    }

    // Verify JSON preview bytes also remained identical after all 10 updates.
    await act(() => { modal.view!.onFormatChange("json"); });
    expect(modal.preview()).toBe(baselineJson);
    expect(now).toHaveBeenCalledTimes(1);

    // Copy and Save export the exact frozen snapshot bytes.
    await act(async () => { modal.view!.onCopy(); });
    await act(() => { modal.view!.onSave(); });
    expect(writeText).toHaveBeenLastCalledWith(baselineJson);
    expect(download).toHaveBeenLastCalledWith(
      expect.stringMatching(/\.json$/),
      "application/json",
      baselineJson,
    );
  });

  it("updates diagnostics once on explicit Refresh, updates capture time, preserves kind/title/notes, and matches Copy & Save byte-for-byte", async () => {
    const modal = mountModal();
    const timestamps = [
      "2026-12-07T08:30:00.000Z",
      "2026-12-07T08:35:00.000Z",
      "2026-12-07T08:40:00.000Z",
    ];
    let idx = 0;
    const now = vi.fn(() => timestamps[idx++] ?? "2026-12-07T08:59:00.000Z");
    const writeText = vi.fn().mockResolvedValue(undefined);
    const download = vi.fn();

    await modal.render({
      open: true,
      onClose: () => undefined,
      initialKind: "feedback",
      now,
      appState: { stage: "initial", activeCount: 1 },
      clipboard: { writeText },
      download,
    });

    // Operator fills in kind, title, and notes.
    await act(() => {
      modal.view!.onKindChange("bug");
      modal.view!.onTitleChange("Queue stall after reconnect");
      modal.view!.onNotesChange("Observed after waking laptop from sleep.");
    });

    const beforeRefreshMd = modal.preview();
    expect(beforeRefreshMd).toContain("initial");
    expect(beforeRefreshMd).toContain("2026-12-07T08:30:00.000Z");

    // Parent pushes newer live appState; preview stays frozen until Refresh is clicked.
    const latestState = { stage: "refreshed-live", activeCount: 7 };
    await modal.render({
      open: true,
      onClose: () => undefined,
      initialKind: "feedback",
      now,
      appState: latestState,
      clipboard: { writeText },
      download,
    });
    expect(modal.preview()).toBe(beforeRefreshMd);
    expect(modal.view!.capturedAt).toBe("2026-12-07T08:30:00.000Z");

    // Click explicit Refresh diagnostics.
    await act(() => { modal.view!.onRefreshDiagnostics(); });

    expect(now).toHaveBeenCalledTimes(2);
    expect(modal.view!.capturedAt).toBe("2026-12-07T08:35:00.000Z");
    expect(modal.view!.kind).toBe("bug");
    expect(modal.view!.title).toBe("Queue stall after reconnect");
    expect(modal.view!.notes).toBe("Observed after waking laptop from sleep.");

    const refreshedHtml = modal.html();
    expect(refreshedHtml).toContain("2026-12-07T08:35:00.000Z");
    const refreshedMd = previewOf(refreshedHtml);
    expect(refreshedMd).toContain("refreshed-live");
    expect(refreshedMd).toContain("Queue stall after reconnect");
    expect(refreshedMd).toContain("Observed after waking laptop from sleep.");
    expect(refreshedMd).toContain("2026-12-07T08:35:00.000Z");
    expect(refreshedMd).not.toContain("initial");

    // Further live appState changes after Refresh do NOT alter the refreshed snapshot.
    await modal.render({
      open: true,
      onClose: () => undefined,
      initialKind: "feedback",
      now,
      appState: { stage: "post-refresh-drift", activeCount: 99 },
      clipboard: { writeText },
      download,
    });
    expect(modal.preview()).toBe(refreshedMd);
    expect(now).toHaveBeenCalledTimes(2);

    // Copy and Save match the refreshed Markdown preview byte-for-byte.
    await act(async () => { modal.view!.onCopy(); });
    await act(() => { modal.view!.onSave(); });
    expect(writeText).toHaveBeenLastCalledWith(refreshedMd);
    expect(download).toHaveBeenLastCalledWith(
      expect.stringMatching(/\.md$/),
      "text/markdown",
      refreshedMd,
    );

    // Switch to JSON and verify Copy and Save match the refreshed JSON preview byte-for-byte.
    await act(() => { modal.view!.onFormatChange("json"); });
    const refreshedJson = modal.preview();
    expect(refreshedJson).toContain("refreshed-live");
    expect(refreshedJson).toContain("2026-12-07T08:35:00.000Z");
    expect(refreshedJson).not.toContain("post-refresh-drift");

    await act(async () => { modal.view!.onCopy(); });
    await act(() => { modal.view!.onSave(); });
    expect(writeText).toHaveBeenLastCalledWith(refreshedJson);
    expect(download).toHaveBeenLastCalledWith(
      expect.stringMatching(/\.json$/),
      "application/json",
      refreshedJson,
    );
  });

  it("captures a fresh snapshot cleanly when closed and reopened", async () => {
    const modal = mountModal();
    const timestamps = ["2026-12-07T08:30:00.000Z", "2026-12-07T09:00:00.000Z"];
    let idx = 0;
    const now = vi.fn(() => timestamps[idx++] ?? "2026-12-07T09:59:00.000Z");

    await modal.render({
      open: true,
      onClose: () => undefined,
      now,
      appState: { session: "first-open" },
    });
    expect(modal.view!.capturedAt).toBe("2026-12-07T08:30:00.000Z");
    expect(modal.preview()).toContain("first-open");

    await act(() => {
      modal.view!.onTitleChange("Old title");
      modal.view!.onNotesChange("Old notes");
    });

    // Close modal.
    await modal.render({
      open: false,
      onClose: () => undefined,
      now,
      appState: { session: "while-closed" },
    });
    expect(modal.view).toBeNull();

    // Reopen modal with fresh appState.
    await modal.render({
      open: true,
      onClose: () => undefined,
      now,
      appState: { session: "second-open" },
    });
    expect(modal.view).not.toBeNull();
    expect(now).toHaveBeenCalledTimes(2);
    expect(modal.view!.capturedAt).toBe("2026-12-07T09:00:00.000Z");
    expect(modal.view!.title).toBe("");
    expect(modal.view!.notes).toBe("");
    const reopenedPreview = modal.preview();
    expect(reopenedPreview).toContain("second-open");
    expect(reopenedPreview).toContain("2026-12-07T09:00:00.000Z");
    expect(reopenedPreview).not.toContain("first-open");
  });

  it("disables both Copy and Save when privacy verification fails", async () => {
    const modal = mountModal();
    const writeText = vi.fn().mockResolvedValue(undefined);
    const download = vi.fn();

    // Non-plain appState fails closed in tryBuildCohortBundle.
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: ["not-a-plain-object"] as unknown as Record<string, unknown>,
      clipboard: { writeText },
      download,
    });

    const html = modal.html();
    expect(html).toContain('role="alert"');
    expect(html).toContain("Report blocked.");
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);

    await act(async () => { modal.view!.onCopy(); });
    await act(() => { modal.view!.onSave(); });
    expect(writeText).not.toHaveBeenCalled();
    expect(download).not.toHaveBeenCalled();

    // Also verify View fails closed if a bundle's text itself fails verifyExportText.
    const okRes = ok({ notes: "clean" });
    if (!okRes.ok) throw new Error("expected ok");
    const tampered: CohortBundleResult = {
      ok: true,
      bundle: { ...okRes.bundle, markdown: `leaked ${FAKE_KEY}` },
    };
    const tamperedHtml = renderToStaticMarkup(<CohortFeedbackModalView {...viewProps({ result: tampered })} />);
    expect(tamperedHtml).toContain('role="alert"');
    expect(tamperedHtml).toContain("Report blocked.");
    expect(tamperedHtml).not.toContain('data-testid="cohort-preview"');
    expect(tamperedHtml).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);
    expect(tamperedHtml).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);
  });

  it("preserves identity learning for long padded usernames so operator notes are still redacted", async () => {
    const modal = mountModal();
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: {
        username: `${" ".repeat(8_000)}SampleName`,
        version: "2.0.0",
      },
    });

    await act(() => {
      modal.view!.onNotesChange("Issue reported by SampleName during reconnect.");
    });

    const md = modal.preview();
    expect(md).not.toContain("SampleName");
    expect(md).toContain("[REDACTED:IDENTITY]");

    await act(() => { modal.view!.onFormatChange("json"); });
    const json = modal.preview();
    expect(json).not.toContain("SampleName");
    expect(json).toContain("[REDACTED:IDENTITY]");
  });

  it("fails closed cleanly without throwing when appState has a throwing enumerable getter", async () => {
    const modal = mountModal();
    const writeText = vi.fn().mockResolvedValue(undefined);
    const download = vi.fn();
    const throwingState: Record<string, unknown> = { okField: "hello" };
    Object.defineProperty(throwingState, "boom", {
      enumerable: true,
      get() {
        throw new Error("getter_exploded");
      },
    });

    await expect(
      modal.render({
        open: true,
        onClose: () => undefined,
        now: () => FIXED_NOW,
        appState: throwingState,
        clipboard: { writeText },
        download,
      }),
    ).resolves.toBeUndefined();

    const html = modal.html();
    expect(html).toContain('role="alert"');
    expect(html).toContain("Report blocked.");
    expect(html).not.toContain('data-testid="cohort-preview"');
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);

    await act(async () => { modal.view!.onCopy(); });
    await act(() => { modal.view!.onSave(); });
    expect(writeText).not.toHaveBeenCalled();
    expect(download).not.toHaveBeenCalled();

    // Refreshing into a throwing getter from a previously healthy snapshot also fails closed without throwing.
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: { okField: "healthy" },
      clipboard: { writeText },
      download,
    });
    await act(() => { modal.view!.onRefreshDiagnostics(); });
    expect(modal.preview()).toContain("healthy");

    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: throwingState,
      clipboard: { writeText },
      download,
    });
    await expect(act(() => { modal.view!.onRefreshDiagnostics(); })).resolves.toBeUndefined();
    const blockedAfterRefresh = modal.html();
    expect(blockedAfterRefresh).toContain("Report blocked.");
    expect(blockedAfterRefresh).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);
    expect(blockedAfterRefresh).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);
  });

  it("keeps oversized extraSensitiveTerms and wide nested appState strictly bounded and fails closed", async () => {
    const modal = mountModal();
    const writeText = vi.fn().mockResolvedValue(undefined);
    const download = vi.fn();

    // Oversized extraSensitiveTerms count.
    const tooManyTerms = Array.from({ length: COHORT_SNAPSHOT_LIMITS.maxExtraTerms + 10 }, (_, i) => `term-${i}`);
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: { version: "1.0.0" },
      extraSensitiveTerms: tooManyTerms,
      clipboard: { writeText },
      download,
    });
    expect(modal.html()).toContain("Report blocked.");
    expect(modal.html()).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);
    expect(modal.html()).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);

    // Oversized extraSensitiveTerms total character count.
    await modal.render({ open: false, onClose: () => undefined, now: () => FIXED_NOW });
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: { version: "1.0.0" },
      extraSensitiveTerms: ["x".repeat(COHORT_SNAPSHOT_LIMITS.maxExtraTermsChars + 1)],
      clipboard: { writeText },
      download,
    });
    expect(modal.html()).toContain("Report blocked.");

    // Wide nested appState exceeding overall node budget (each object is under per-object key cap).
    const wideState: Record<string, unknown> = {};
    const branches = 50;
    const leavesPerBranch = Math.ceil((COHORT_SNAPSHOT_LIMITS.maxNodes + 500) / branches);
    for (let b = 0; b < branches; b++) {
      const child: Record<string, number> = {};
      for (let l = 0; l < leavesPerBranch; l++) child[`k${l}`] = l;
      wideState[`b${b}`] = child;
    }
    await modal.render({ open: false, onClose: () => undefined, now: () => FIXED_NOW });
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: wideState,
      clipboard: { writeText },
      download,
    });
    expect(modal.html()).toContain("Report blocked.");
    expect(modal.html()).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);
    expect(modal.html()).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);

    // Aggregate appState character budget exceeding COHORT_SNAPSHOT_LIMITS.maxTotalChars fails closed.
    await modal.render({ open: false, onClose: () => undefined, now: () => FIXED_NOW });
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: { big: "a".repeat(COHORT_SNAPSHOT_LIMITS.maxTotalChars + 1) },
      clipboard: { writeText },
      download,
    });
    expect(modal.html()).toContain("Report blocked.");
    expect(modal.html()).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);
    expect(modal.html()).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);

    // Cumulative maxTotalChars enforcement across multiple individually under-budget strings.
    const chunkSize = 1_800;
    const chunkCount = Math.floor(COHORT_SNAPSHOT_LIMITS.maxTotalChars / chunkSize) + 1;
    await modal.render({ open: false, onClose: () => undefined, now: () => FIXED_NOW });
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: { chunks: Array.from({ length: chunkCount }, () => "a".repeat(chunkSize)) },
      clipboard: { writeText },
      download,
    });
    expect(modal.html()).toContain("Report blocked.");
    expect(modal.html()).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);
    expect(modal.html()).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);
  });

  it("does not reuse a depth-clipped clone of a shared object at a shallower path", async () => {
    const modal = mountModal();
    const shared = { profile: { username: "SampleName" } };
    // Build a 6-wrapper path so `shared` sits at depth 7 (< COHORT_BUNDLE_LIMITS.maxDepth = 8)
    // and `shared.profile` hits the depth cutoff at depth 8, followed by a shallow reference
    // to the exact same `shared` object. A WeakMap-cached cloner would cache `shared` as
    // `{ profile: {} }` and drop `username`; the ancestor-Set cloner re-walks it at depth 1.
    let deep: Record<string, unknown> = shared;
    for (let i = 0; i < 6; i++) {
      deep = { child: deep };
    }
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: { deepFirst: deep, shallowSecond: shared },
    });
    await act(() => {
      modal.view!.onNotesChange("Operator note mentioning SampleName");
    });
    const preview = modal.preview();
    expect(preview).toContain("Operator note mentioning");
    expect(preview).not.toContain("SampleName");
    expect(preview).toContain("[REDACTED:IDENTITY]");
  });

  it('preserves own "__proto__" keys during snapshot cloning so nested identities are still learned and redacted', async () => {
    const modal = mountModal();
    const stateWithOwnProto = JSON.parse('{"__proto__":{"username":"SampleName"}}') as Record<string, unknown>;
    expect(Object.prototype.hasOwnProperty.call(stateWithOwnProto, "__proto__")).toBe(true);

    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: stateWithOwnProto,
    });
    await act(() => {
      modal.view!.onNotesChange("Operator note mentioning SampleName");
    });

    const md = modal.preview();
    expect(md).toContain("Operator note mentioning");
    expect(md).not.toContain("SampleName");
    expect(md).toContain("[REDACTED:IDENTITY]");

    await act(() => { modal.view!.onFormatChange("json"); });
    const json = modal.preview();
    expect(json).not.toContain("SampleName");
    expect(json).toContain("[REDACTED:IDENTITY]");
  });

  it("charges bigint decimal length against maxTotalChars and fails closed when exceeded", async () => {
    const modal = mountModal();
    const writeText = vi.fn().mockResolvedValue(undefined);
    const download = vi.fn();

    // 1n << 850_000n has ~255,875 decimal digits (> COHORT_SNAPSHOT_LIMITS.maxTotalChars = 250_000).
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: { hugeBigInt: 1n << 850_000n },
      clipboard: { writeText },
      download,
    });

    const html = modal.html();
    expect(html).toContain('role="alert"');
    expect(html).toContain("Report blocked.");
    expect(html).not.toContain('data-testid="cohort-preview"');
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);

    await act(async () => { modal.view!.onCopy(); });
    await act(() => { modal.view!.onSave(); });
    expect(writeText).not.toHaveBeenCalled();
    expect(download).not.toHaveBeenCalled();

    // Exact decimal length boundary: remaining = 8 chars, 100_000_000n has 7 hex digits (minChars = 8)
    // but 9 decimal digits, so exact String(value).length accounting must still fail closed.
    await modal.render({ open: false, onClose: () => undefined, now: () => FIXED_NOW });
    await modal.render({
      open: true,
      onClose: () => undefined,
      now: () => FIXED_NOW,
      appState: {
        p: "a".repeat(COHORT_SNAPSHOT_LIMITS.maxTotalChars - 10),
        v: 100_000_000n,
      },
      clipboard: { writeText },
      download,
    });
    const boundaryHtml = modal.html();
    expect(boundaryHtml).toContain("Report blocked.");
    expect(boundaryHtml).toMatch(/<button[^>]*disabled=""[^>]*>Copy to clipboard</);
    expect(boundaryHtml).toMatch(/<button[^>]*disabled=""[^>]*>Save as file</);
  });

  it("captures only once per opening and once per reopen under React StrictMode", async () => {
    const modal = mountModal({ strict: true });
    const timestamps = [
      "2026-12-07T08:30:00.000Z",
      "2026-12-07T09:00:00.000Z",
      "2026-12-07T09:30:00.000Z",
    ];
    let idx = 0;
    const now = vi.fn(() => timestamps[idx++] ?? "2026-12-07T09:59:00.000Z");

    await modal.render({
      open: true,
      onClose: () => undefined,
      now,
      appState: { session: "strict-first" },
    });
    expect(now).toHaveBeenCalledTimes(1);
    expect(modal.view!.capturedAt).toBe("2026-12-07T08:30:00.000Z");
    expect(modal.preview()).toContain("strict-first");

    // Live updates while open do not trigger any additional capture.
    await modal.render({
      open: true,
      onClose: () => undefined,
      now,
      appState: { session: "strict-drift" },
    });
    expect(now).toHaveBeenCalledTimes(1);
    expect(modal.preview()).toContain("strict-first");

    // Close and reopen: captures exactly once more.
    await modal.render({
      open: false,
      onClose: () => undefined,
      now,
      appState: { session: "strict-closed" },
    });
    expect(modal.view).toBeNull();
    expect(now).toHaveBeenCalledTimes(1);

    await modal.render({
      open: true,
      onClose: () => undefined,
      now,
      appState: { session: "strict-reopened" },
    });
    expect(now).toHaveBeenCalledTimes(2);
    expect(modal.view!.capturedAt).toBe("2026-12-07T09:00:00.000Z");
    expect(modal.preview()).toContain("strict-reopened");
    expect(modal.preview()).not.toContain("strict-first");
  });
});

describe("CohortFeedbackModal source guard", () => {
  it("contains no network, IPC or remote-upload references", async () => {
    const mod = "node:fs";
    const fs = (await import(/* @vite-ignore */ mod)) as { readFileSync: (p: URL, enc: "utf8") => string };
    const url = new URL("./CohortFeedbackModal.tsx", import.meta.url);
    const src = fs.readFileSync(url, "utf8");
    for (const banned of [/\bfetch\s*\(/, /XMLHttpRequest/, /WebSocket/, /sendBeacon/, /EventSource/, /@tauri-apps/, /invoke\s*\(/, /https?:\/\//]) {
      expect(src).not.toMatch(banned);
    }
  });
});
