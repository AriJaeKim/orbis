import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const richMd = require("../web/assets/rich_text_markdown.js");

function createMockDocument() {
  class MockNode {
    constructor(type) {
      this.nodeType = type;
      this.childNodes = [];
    }
    append(...nodes) { this.childNodes.push(...nodes); }
    addEventListener() {}
    appendChild(child) {
      this.childNodes.push(child);
      return child;
    }
    append(...nodes) { this.childNodes.push(...nodes); }
    addEventListener() {}
    replaceChildren(...nodes) {
      this.childNodes = [...nodes];
    }
  }
  class MockText extends MockNode {
    constructor(text) {
      super(3);
      this.textContent = String(text);
    }
  }
  class MockElement extends MockNode {
    constructor(tag) {
      super(1);
      this.tagName = tag.toUpperCase();
      this.className = "";
      this.style = {};
      this.attributes = Object.create(null);
      this._textContent = "";
    }
    set textContent(v) {
      this._textContent = String(v);
      this.childNodes = [];
    }
    get textContent() {
      if (this.childNodes.length === 0) return this._textContent;
      return this.childNodes.map((c) => c.textContent).join("");
    }
    setAttribute(k, v) {
      this.attributes[k] = String(v);
    }
    getAttribute(k) {
      return this.attributes[k] ?? null;
    }
    querySelectorAll(tag) {
      const target = tag.toUpperCase();
      const out = [];
      const walk = (node) => {
        for (const c of node.childNodes) {
          if (c.nodeType === 1) {
            if (c.tagName === target || (tag.startsWith(".") && c.className.split(/\s+/).includes(tag.slice(1)))) {
              out.push(c);
            }
            walk(c);
          }
        }
      };
      walk(this);
      return out;
    }
  }
  return {
    createElement: (tag) => new MockElement(tag),
    createTextNode: (text) => new MockText(text),
    MockElement,
  };
}

function loadWebRenderRichText(doc, media = false) {
  const html = fs.readFileSync(path.resolve("web/index.html"), "utf8");
  const start = html.indexOf("  function appendInlineRich(parent, text) {");
  const end = html.indexOf("  // 1. Compact Auto pill:", start);
  assert.ok(start !== -1 && end !== -1, "could not locate fwRenderRichText in web/index.html");
  const snippet = html.slice(start, end);
  const windowObj = {
    fwRichMarkdown: richMd,
    fwThreadMedia: null,
  };
  const ctx = vm.createContext({
    window: windowObj,
    document: doc,
    isSafeMediaUrl: () => false,
    isValidThreadLinkId: (id) => /^[A-Za-z0-9][\w.:-]{0,95}$/.test(id),
    createThreadChipEl: (label, id) => {
      const btn = doc.createElement("button");
      btn.className = "fw-md-thread-chip";
      btn.textContent = label;
      btn.setAttribute("data-fw-thread-id", id);
      return btn;
    },
    extractVisualSpec: () => null,
    createSandboxedVisualCardEl: () => doc.createElement("div"),
  });
  if (media) vm.runInContext(fs.readFileSync("web/assets/thread_media.js", "utf8"), ctx);
  vm.runInContext(snippet, ctx);
  assert.equal(typeof windowObj.fwRenderRichText, "function");
  return windowObj.fwRenderRichText;
}

test("renders GFM markdown table as horizontally scrollable table with alignments and inline formatting", () => {
  const doc = createMockDocument();
  const render = loadWebRenderRichText(doc);
  const container = doc.createElement("div");

  const md = [
    "Summary before table:",
    "| Live daemon | RSS | Latency |",
    "| :--- | :---: | ---: |",
    "| `fw-daemon` | **42 MB** | 1.8 ms |",
    "| `rag\\|idx` | 18 MB | 0.9 ms |",
    "",
    "Trailing note.",
  ].join("\n");

  render(container, md);

  const wraps = container.querySelectorAll(".fw-md-table-wrap");
  assert.equal(wraps.length, 1);
  const tables = wraps[0].querySelectorAll("table");
  assert.equal(tables.length, 1);
  assert.equal(tables[0].className, "fw-md-table");

  const ths = tables[0].querySelectorAll("th");
  assert.deepEqual(ths.map((el) => el.textContent), ["Live daemon", "RSS", "Latency"]);
  assert.deepEqual(ths.map((el) => el.style.textAlign), ["left", "center", "right"]);

  const tds = tables[0].querySelectorAll("td");
  assert.equal(tds.length, 6);
  assert.equal(tds[0].querySelectorAll("code")[0].textContent, "fw-daemon");
  assert.equal(tds[1].querySelectorAll("strong")[0].textContent, "42 MB");
  assert.equal(tds[2].textContent, "1.8 ms");
  assert.equal(tds[3].querySelectorAll("code")[0].textContent, "rag|idx");
});

test("renders %USERPROFILE% and local Windows/POSIX path links as safe path chips", () => {
  const doc = createMockDocument();
  const render = loadWebRenderRichText(doc);
  const container = doc.createElement("div");

  const md = [
    "Artifacts: [Benchmark](%USERPROFILE%/.fleet-watch/scratch/bench.md),",
    "[Collab note](%USERPROFILE%/Documents/collab.md),",
    "[Home config](~/.fleet-watch/config.json),",
    "[Windows path](C:/work/project/notes.md),",
    "[POSIX path](/var/log/orbis.log),",
    "and [Docs](https://example.com/docs).",
  ].join(" ");

  render(container, md);

  const chips = container.querySelectorAll(".fw-md-path-chip");
  assert.equal(chips.length, 5);
  assert.deepEqual(
    chips.map((c) => [c.tagName, c.textContent, c.title]),
    [
      ["SPAN", "Benchmark", "%USERPROFILE%/.fleet-watch/scratch/bench.md"],
      ["SPAN", "Collab note", "%USERPROFILE%/Documents/collab.md"],
      ["SPAN", "Home config", "~/.fleet-watch/config.json"],
      ["SPAN", "Windows path", "C:/work/project/notes.md"],
      ["SPAN", "POSIX path", "/var/log/orbis.log"],
    ],
  );
  // No raw markdown bracket syntax left behind for local paths
  assert.ok(!container.textContent.includes("%USERPROFILE%"));

  // Only the https link is an <a> element
  const anchors = container.querySelectorAll("a");
  assert.equal(anchors.length, 1);
  assert.equal(anchors[0].href, "https://example.com/docs");
  assert.equal(anchors[0].rel, "noopener noreferrer");
});

test("blocks javascript:/data: XSS schemes and escapes hostile table/link content", () => {
  const doc = createMockDocument();
  const render = loadWebRenderRichText(doc);
  const container = doc.createElement("div");

  const hostile = [
    "[pwn](javascript:alert(1)) [d](data:text/html,<script>alert(1)</script>)",
    "[<img src=x onerror=alert(1)>](%USERPROFILE%/Documents/collab.md)",
    "",
    "| <script>alert(1)</script> | Link |",
    "| --- | --- |",
    "| <b onmouseover=alert(1)>x</b> | [bad](%USERPROFILE%/a\" onmouseover=\"alert(1)) |",
  ].join("\n");

  render(container, hostile);

  // Never create any <a>, <script>, <img>, or <b> elements
  assert.equal(container.querySelectorAll("a").length, 0);
  assert.equal(container.querySelectorAll("script").length, 0);
  assert.equal(container.querySelectorAll("img").length, 0);
  assert.equal(container.querySelectorAll("b").length, 0);

  // Path chips remain <span> with escaped textContent/title
  const chips = container.querySelectorAll(".fw-md-path-chip");
  assert.equal(chips.length, 2);
  assert.equal(chips[0].tagName, "SPAN");
  assert.equal(chips[0].textContent, "<img src=x onerror=alert(1)>");
  assert.equal(chips[1].tagName, "SPAN");
  assert.equal(chips[1].textContent, "bad");
  assert.equal(chips[1].title, "%USERPROFILE%/a\" onmouseover=\"alert(1");

  // Helper rejects unsafe schemes directly
  assert.equal(richMd.isSafeLocalPath("javascript:alert(1)"), false);
  assert.equal(richMd.isSafeLocalPath("  JAVASCRIPT:alert(1)"), false);
  assert.equal(richMd.isSafeLocalPath("data:text/html,hi"), false);
  assert.equal(richMd.isSafeLocalPath("vbscript:msgbox(1)"), false);
  assert.equal(richMd.isSafeLocalPath("%USERPROFILE%/Documents/collab.md"), true);
});

test("caps markdown table columns and total rendered cells to prevent DOM amplification", () => {
  const doc = createMockDocument();
  const render = loadWebRenderRichText(doc);

  // 1) Wide crafted table (> MAX_TABLE_COLUMNS) falls back cleanly to plain text with 0 table cells.
  const wideCols = richMd.MAX_TABLE_COLUMNS + 20;
  const wideHeader = `| ${Array.from({ length: wideCols }, (_, i) => `c${i}`).join(" | ")} |`;
  const wideSep = `| ${Array.from({ length: wideCols }, () => "---").join(" | ")} |`;
  const wideRow = `| ${Array.from({ length: wideCols }, () => "x").join(" | ")} |`;
  assert.equal(richMd.isTableStart([wideHeader, wideSep, wideRow], 0), false);

  const wideContainer = doc.createElement("div");
  render(wideContainer, [wideHeader, wideSep, wideRow].join("\n"));
  assert.equal(wideContainer.querySelectorAll("table").length, 0);
  assert.equal(wideContainer.querySelectorAll("td").length, 0);

  // Direct renderMarkdownTable call on wide table also falls back to plain <pre>.
  const directWide = richMd.renderMarkdownTable([wideHeader, wideSep, wideRow, "after"], 0, doc, (el, txt) => {
    el.textContent = txt;
  });
  assert.equal(directWide.element.tagName, "PRE");
  assert.equal(directWide.nextIndex, 3);

  // 2) Tall table exceeding MAX_TABLE_CELLS truncates cleanly with a note and advances past remaining rows.
  const cols = 20;
  const totalBodyRows = 250; // 20 * 251 = 5,020 cells > 2,000 cap
  const tallLines = [
    `| ${Array.from({ length: cols }, (_, i) => `h${i}`).join(" | ")} |`,
    `| ${Array.from({ length: cols }, () => "---").join(" | ")} |`,
    ...Array.from({ length: totalBodyRows }, (_, r) => `| r${r} |`),
    "",
    "Trailing paragraph.",
  ];
  const tallContainer = doc.createElement("div");
  render(tallContainer, tallLines.join("\n"));
  const ths = tallContainer.querySelectorAll("th");
  const tds = tallContainer.querySelectorAll("td");
  assert.equal(ths.length, cols);
  assert.ok(ths.length + tds.length <= richMd.MAX_TABLE_CELLS);
  assert.equal(ths.length + tds.length, 2000);
  const notes = tallContainer.querySelectorAll(".fw-md-table-truncated");
  assert.equal(notes.length, 1);
  assert.match(notes[0].textContent, /151 more rows omitted/);
  assert.ok(tallContainer.textContent.includes("Trailing paragraph."));
});

test("chat lists and backticked host paths preview through local media", () => {
  const doc = createMockDocument();
  const render = loadWebRenderRichText(doc, true);
  const container = doc.createElement("div");
  render(container, [
    "Host images:",
    "- uploads/att-example.jpg",
    "- `output/chart.png`",
    "- media/frame.webp",
    "- uploads/notes.txt",
    "",
    "1. C:/workspace/frame 01.png",
    "2. output/../private.png",
    "",
    "Inline path `artifacts/render.png` in text.",
  ].join("\n"));
  assert.deepEqual(container.querySelectorAll("img").map(img => img.src), [
    "/v1/uploads/att-example.jpg",
    "/v1/media/local?path=output%2Fchart.png",
    "/v1/media/local?path=media%2Fframe.webp",
    "/v1/media/local?path=C%3A%2Fworkspace%2Fframe%2001.png",
    "/v1/media/local?path=artifacts%2Frender.png",
  ]);
  assert.match(container.textContent, /notes\.txt/);
  assert.match(container.textContent, /private\.png/);
});
