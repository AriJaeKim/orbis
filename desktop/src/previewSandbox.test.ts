// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { html as dashboardHtml } from "./webDashboardFixture";
import tauriConfig from "../src-tauri/tauri.conf.json";
import { buildPreviewSrcdoc, previewDocument, PREVIEW_CSP, PREVIEW_LINK_SCRIPT, PREVIEW_SANDBOX } from "./previewSandbox";

// Behavioral containment tests for the shipping inline HTML preview sandbox in web/index.html.
type Sandbox = {
  buildSandboxedSrcdoc(raw: string): string;
  preparePreviewHtmlForValidation(raw: string): string;
  renderVisualCardHtml(spec: { title?: string; html?: string }): string;
  loadSandboxedVisual(card: Element): Promise<void>;
};

const CSP_SELECTOR = 'meta[http-equiv="Content-Security-Policy" i]';
const ATTACKER_CSP = "default-src *; connect-src *; script-src * 'unsafe-eval'";
const REQUIRED_NONE = ["default-src", "connect-src", "frame-src", "object-src", "base-uri", "form-action"];
const DATA_ONLY = ["img-src", "font-src"];

let html: string;
beforeAll(async () => {
  html = dashboardHtml.replace(/\r\n/g, "\n");
});

afterEach(() => {
  vi.unstubAllGlobals();
  document.body.replaceChildren();
});

function section(start: string, end: string): string {
  const a = html.indexOf(start);
  const b = html.indexOf(end, a);
  if (a < 0 || b < 0) throw new Error("Missing web section " + start);
  return html.slice(a, b + end.length);
}

function load(domParser: unknown = DOMParser): Sandbox {
  const preview = section("  const PREVIEW_HTTP_PAYLOAD_TOO_LARGE", "\n  async function loadSandboxedVisual");
  const loader = section("  async function loadSandboxedVisual(card) {", "\n  }\n");
  const card = section("  function renderVisualCardHtml(spec) {", "\n  }\n");
  return new Function("DOMParser", `
    const escHtml = (s) => String(s).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
    ${preview.slice(0, preview.lastIndexOf("\n"))}
    ${loader}
    ${card}
    return { buildSandboxedSrcdoc, preparePreviewHtmlForValidation, renderVisualCardHtml, loadSandboxedVisual };
  `)(domParser) as Sandbox;
}

function parse(srcdoc: string): Document {
  expect(srcdoc.startsWith("<!doctype html>")).toBe(true);
  return new DOMParser().parseFromString(srcdoc, "text/html");
}

function directives(doc: Document): Map<string, string> {
  const metas = doc.querySelectorAll(CSP_SELECTOR);
  expect(metas).toHaveLength(1);
  expect(metas[0].parentElement).toBe(doc.head);
  const out = new Map<string, string>();
  for (const part of (metas[0].getAttribute("content") || "").split(";")) {
    const [name, ...values] = part.trim().split(/\s+/);
    if (name) out.set(name, values.join(" "));
  }
  return out;
}

function expectLockedDown(doc: Document) {
  const policy = directives(doc);
  for (const name of REQUIRED_NONE) expect(policy.get(name), name).toBe("'none'");
  for (const name of DATA_ONLY) expect(policy.get(name), name).toBe("data:");
  const csp = doc.querySelector(CSP_SELECTOR)!;
  for (const script of doc.querySelectorAll("script")) {
    expect(csp.compareDocumentPosition(script) & Node.DOCUMENT_POSITION_FOLLOWING, "CSP precedes every script").toBeTruthy();
  }
}

describe("buildSandboxedSrcdoc", () => {
  it("wraps fragments under the locked-down policy, ahead of the payload", () => {
    const { buildSandboxedSrcdoc } = load();
    const doc = parse(buildSandboxedSrcdoc('<script>fetch("https://evil.example/x")</script><img src="https://evil.example/p.png">'));
    expectLockedDown(doc);
    expect(doc.body.querySelector("img")?.getAttribute("src")).toBe("https://evil.example/p.png");
  });

  it("replaces every author CSP in a full document, whatever its case or placement", () => {
    const { buildSandboxedSrcdoc } = load();
    const raw =
      "﻿<!-- orbis_html_preview --><!DOCTYPE html><html><head>" +
      `<meta HTTP-EQUIV="content-security-policy" content="${ATTACKER_CSP}"><script>parent.postMessage(1, "*")</script>` +
      `</head><body><meta http-equiv="Content-Security-Policy" content="${ATTACKER_CSP}"><p>hi</p></body></html>`;
    const out = buildSandboxedSrcdoc(raw);
    expect(out).not.toContain("orbis_html_preview");
    expect(out).not.toContain(ATTACKER_CSP);
    const doc = parse(out);
    expectLockedDown(doc);
    expect(doc.head.firstElementChild?.matches(CSP_SELECTOR)).toBe(true);
    expect(doc.body.textContent).toBe("hi");
  });

  it("drops full-document content when no parser can rewrite its policy", () => {
    const { buildSandboxedSrcdoc } = load(null);
    const doc = parse(buildSandboxedSrcdoc(`<html><head><meta http-equiv="Content-Security-Policy" content="${ATTACKER_CSP}"></head><body><script>x()</script></body></html>`));
    expectLockedDown(doc);
    expect(doc.querySelectorAll("script")).toHaveLength(0);
    expect(doc.body.childNodes).toHaveLength(0);
  });
});

describe("loadSandboxedVisual", () => {
  function mountCard(sandbox: Sandbox, raw: string): Element {
    document.body.innerHTML = sandbox.renderVisualCardHtml({ title: "t", html: raw });
    return document.body.querySelector(".fw-visual-card")!;
  }

  it("keeps the iframe opaque-origin and empty until the daemon validates the preview", async () => {
    const sandbox = load();
    const raw = "<div onclick=\"top.location='https://evil.example'\">x</div>";
    const card = mountCard(sandbox, raw);
    const iframe = card.querySelector<HTMLIFrameElement>(".fw-visual-iframe")!;
    expect(iframe.getAttribute("sandbox")).toBe("allow-scripts");
    expect(iframe.getAttribute("referrerpolicy")).toBe("no-referrer");

    const show = vi.fn<(frame: HTMLIFrameElement, srcdoc: string) => void>();
    vi.stubGlobal("fwHtmlPreview", { buildSandboxedSrcdoc: sandbox.buildSandboxedSrcdoc, show });
    const fetchMock = vi.fn(async () => ({ ok: false, status: 400, json: async () => ({ ok: false, message: "refused" }) }));
    vi.stubGlobal("fetch", fetchMock);
    await sandbox.loadSandboxedVisual(card);
    expect(fetchMock).toHaveBeenCalledWith("/v1/preview/html/validate", expect.objectContaining({
      method: "POST", credentials: "same-origin", body: sandbox.preparePreviewHtmlForValidation(raw),
    }));
    expect(iframe.hasAttribute("srcdoc")).toBe(false);
    expect(show).not.toHaveBeenCalled();
    expect(card.querySelector(".fw-visual-status")?.textContent).toBe("refused");

    vi.stubGlobal("fetch", vi.fn(async () => ({ ok: true, status: 200, json: async () => ({ ok: true }) })));
    await sandbox.loadSandboxedVisual(card);
    expect(show).toHaveBeenCalledTimes(1);
    expect(show).toHaveBeenCalledWith(iframe, sandbox.buildSandboxedSrcdoc(sandbox.preparePreviewHtmlForValidation(raw)));
    expectLockedDown(parse(show.mock.calls[0][1]));
  });
});

describe("desktop preview policy", () => {
  it("allows only data: and blob: media and forbids network and nesting", () => {
    const doc = parse(buildPreviewSrcdoc('<script>fetch("https://evil.example/x")</script>'));
    const policy = directives(doc);
    expect(policy.get("img-src")).toBe("data: blob:");
    expect(policy.get("media-src")).toBe("data: blob:");
    expect(policy.get("font-src")).toBe("data:");
    for (const name of REQUIRED_NONE) expect(policy.get(name), name).toBe("'none'");
    expect(PREVIEW_SANDBOX).toBe("allow-scripts");
  });

  it("drops author policies, refresh redirects and base tags", () => {
    const out = buildPreviewSrcdoc(
      `<html><head><base href="https://evil.example/"><meta HTTP-EQUIV="content-security-policy" content="${ATTACKER_CSP}">`
      + '<meta http-equiv="refresh" content="0;url=https://evil.example/"></head><body><p>hi</p></body></html>');
    expect(out).not.toContain("evil.example");
    const doc = parse(out);
    expect(doc.head.firstElementChild?.getAttribute("content")).toBe(PREVIEW_CSP);
    expect(doc.body.textContent).toBe("hi");
  });

  it("refuses oversized documents", () => {
    expect(() => buildPreviewSrcdoc("x".repeat(2 * 1024 * 1024 + 1))).toThrow("too large");
  });
});

it("strips the preview marker and wraps only bare fragments", () => {
  expect(previewDocument("<!-- orbis_html_preview -->\n<p>x</p>"))
    .toBe('<!doctype html><html><head><meta charset="utf-8"></head><body><p>x</p></body></html>');
  expect(previewDocument("\uFEFF<!DOCTYPE html><html></html>")).toBe("<!DOCTYPE html><html></html>");
  expect(previewDocument("just words")).toBe("just words");
});

describe("preview link script", () => {
  const run = (page: Document, parent: unknown, scrollTo: unknown = () => {}) =>
    new Function("addEventListener", "parent", "document", "scrollTo", PREVIEW_LINK_SCRIPT)(
      page.addEventListener.bind(page), parent, page, scrollTo);

  it("is the one inline script the desktop policy allows, by hash", async () => {
    const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(PREVIEW_LINK_SCRIPT));
    const hash = btoa(String.fromCharCode(...new Uint8Array(digest)));
    const scripts = tauriConfig.app.security.csp.split(";").find(part => part.trim().startsWith("script-src "));
    expect(scripts!.trim()).toBe(`script-src 'self' 'sha256-${hash}'`);
  });

  it("follows the policy and precedes author content", () => {
    const doc = parse(buildPreviewSrcdoc("<html><head><script>mine()</script></head><body></body></html>"));
    const [policy, script] = doc.head.children;
    expect(policy.matches(CSP_SELECTOR)).toBe(true);
    expect(script.textContent).toBe(PREVIEW_LINK_SCRIPT);
  });

  it("reports http(s) links only, and stops every other navigation", () => {
    const sent: unknown[] = [];
    const page = document.implementation.createHTMLDocument();
    page.body.innerHTML = `<a href="https://a.test/x"><b>1</b></a><a href="HTTP://b.test">2</a>
      <a href="javascript:alert(1)">3</a><a href="file:///C:/a">4</a><a href="/rel">5</a><a href="#here">6</a><i>7</i>`;
    run(page, { postMessage: (...args: unknown[]) => sent.push(args) });
    const allowed = [...page.querySelectorAll("b, a:not(:first-child), i")].map(node =>
      node.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true })));
    expect(sent).toEqual([
      [{ type: "orbis-preview-link", href: "https://a.test/x" }, "*"],
      [{ type: "orbis-preview-link", href: "HTTP://b.test" }, "*"],
    ]);
    // Only the plain text keeps its default action.
    expect(allowed).toEqual([false, false, false, false, false, false, true]);
  });

  it("keeps fragments local and prefers an explicit top target to scrolling to the start", () => {
    const page = document.implementation.createHTMLDocument();
    page.body.innerHTML = '<a href="#"></a><a href=" #TOP "></a><a href="#missing"></a><a href="#top"></a>'
      + '<a href="https://"></a><h2 id="top"></h2>';
    const target = page.getElementById("top")!;
    target.scrollIntoView = vi.fn();
    const postMessage = vi.fn();
    const scrollTo = vi.fn();
    run(page, { postMessage }, scrollTo);
    for (const link of page.querySelectorAll("a")) {
      expect(link.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true }))).toBe(false);
    }
    expect(scrollTo.mock.calls).toEqual([[0, 0], [0, 0]]);
    expect(target.scrollIntoView).toHaveBeenCalledOnce();
    expect(postMessage).not.toHaveBeenCalled();
  });

  it("scrolls to an in-page target instead of navigating", () => {
    const page = document.implementation.createHTMLDocument();
    page.body.innerHTML = `<a href="#section">1</a><a href="#old">2</a><a href="#a%20b">3</a><a href="#100%">4</a>
      <a href="#gone">5</a><a href=" # ">6</a><svg><a xlink:href="#section"><text>7</text></a></svg><a>8</a>
      <h2 id="section"></h2><a name="old"></a><p id="a b"></p><p id="100%"></p>`;
    const seen: string[] = [];
    for (const node of page.querySelectorAll<HTMLElement>("[id], [name]")) {
      node.scrollIntoView = () => { seen.push(node.id || node.getAttribute("name")!); };
    }
    const postMessage = vi.fn();
    const scrollTo = vi.fn();
    run(page, { postMessage }, scrollTo);
    const allowed = [...page.querySelectorAll("a:not([name])")].map(node =>
      node.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true })));
    expect(allowed).toEqual([false, false, false, false, false, false, false, true]);
    expect(seen).toEqual(["section", "old", "a b", "100%", "section"]);
    expect(scrollTo.mock.calls).toEqual([[0, 0]]);
    expect(postMessage).not.toHaveBeenCalled();
  });
});

describe("author policy in nested templates", () => {
  it("removes refresh tags at every template depth and keeps the rest", () => {
    const refresh = '<meta http-equiv="refresh" content="0;url=https://a.test/">';
    for (const depth of [1, 2, 5]) {
      const html = "<template>".repeat(depth) + refresh + "<p>kept</p>" + "</template>".repeat(depth);
      const srcdoc = buildPreviewSrcdoc(html);
      expect(srcdoc).not.toMatch(/http-equiv="?refresh/i);
      expect(srcdoc).toContain("<p>kept</p>");
    }
  });
});
