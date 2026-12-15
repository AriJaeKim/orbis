// @vitest-environment jsdom
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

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
  const mod = "node:fs";
  const fs = (await import(/* @vite-ignore */ mod)) as { readFileSync(path: string, enc: string): string };
  html = fs.readFileSync("../web/index.html", "utf8").replace(/\r\n/g, "\n");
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

    const fetchMock = vi.fn(async () => ({ ok: false, status: 400, json: async () => ({ ok: false, message: "refused" }) }));
    vi.stubGlobal("fetch", fetchMock);
    await sandbox.loadSandboxedVisual(card);
    expect(fetchMock).toHaveBeenCalledWith("/v1/preview/html/validate", expect.objectContaining({
      method: "POST", credentials: "same-origin", body: sandbox.preparePreviewHtmlForValidation(raw),
    }));
    expect(iframe.hasAttribute("srcdoc")).toBe(false);
    expect(card.querySelector(".fw-visual-status")?.textContent).toBe("refused");

    vi.stubGlobal("fetch", vi.fn(async () => ({ ok: true, status: 200, json: async () => ({ ok: true }) })));
    await sandbox.loadSandboxedVisual(card);
    expect(iframe.srcdoc).toBe(sandbox.buildSandboxedSrcdoc(raw));
    expectLockedDown(parse(iframe.srcdoc));
  });
});
