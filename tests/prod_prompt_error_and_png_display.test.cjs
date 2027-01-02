const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const vm = require("node:vm");

const read = (p) => readFileSync(require.resolve("../web/" + p), "utf8");
const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");

function section(start, end) {
  const i = html.indexOf(start);
  const j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i, `missing section: ${start} .. ${end}`);
  return html.slice(i, j);
}

function makeDom() {
  const element = (tag) => {
    const attrs = {};
    return {
      tag,
      children: [],
      attrs,
      className: "",
      textContent: "",
      isConnected: true,
      setAttribute(k, v) { attrs[k] = String(v); },
      getAttribute(k) { return attrs[k] ?? null; },
      append(...nodes) { this.children.push(...nodes); },
      appendChild(node) { this.children.push(node); },
      replaceChildren(...nodes) { this.children = nodes; },
      addEventListener() {},
      replaceWith() {}
    };
  };
  return {
    createElement: element,
    createTextNode: (t) => ({ nodeType: 3, text: String(t) }),
    body: element("body"),
    querySelectorAll: () => []
  };
}

test("web/index.html loads thread_media and core asset scripts via root-absolute /assets/ URLs", () => {
  const { rawPage, stylesheetImports } = require("./support/web_page.cjs");
  const page = rawPage();
  const head = page.slice(0, page.indexOf("</head>"));
  // The head links an entry stylesheet that imports it; stylesheetImports only follows root-absolute URLs.
  const entries = [...head.matchAll(/<link\b[^>]*rel="stylesheet"[^>]*href="\/?(assets\/styles\/[^"]+)">/g)];
  assert.ok(entries.some(([, path]) => stylesheetImports(path).includes("assets/styles/thread_media.css")));
  const start = page.indexOf('<script src="/assets/backlog_panel.js" defer></script>');
  const end = page.indexOf('<script defer src="/assets/bundles/dashboard.js"></script>', start);
  assert.ok(start >= 0 && end > start);
  const block = page.slice(start, end);
  assert.match(block, /<script defer src="\/assets\/thread_media\.js"><\/script>/);
  assert.doesNotMatch(block, /(?:src|href)="assets\//);
});

test("isSafeMediaUrl allows /v1/uploads/ and /v1/media/local? while blocking unsafe inputs", () => {
  const ctx = vm.createContext({});
  vm.runInContext(section("function isSafeMediaUrl(", "function isValidThreadLinkId("), ctx);
  const { isSafeMediaUrl } = ctx;

  assert.equal(isSafeMediaUrl("/api/uploads/att-1.png"), true);
  assert.equal(isSafeMediaUrl("/v1/uploads/att-1.png"), true);
  assert.equal(isSafeMediaUrl("/v1/media/local?path=C%3A%2Fwork%2Fdemo%2Fbar.png"), true);
  assert.equal(isSafeMediaUrl("/v1/media/local?path=output%2Fchart.webp"), true);

  assert.equal(isSafeMediaUrl("/v1/uploads/../etc/passwd"), false);
  assert.equal(isSafeMediaUrl("/v1/uploads/a%2Fb.png"), false);
  assert.equal(isSafeMediaUrl("/v1/media/local?path=..%2Fsecret.png"), false);
  assert.equal(isSafeMediaUrl("/v1/media/local?path=%2F%2Fevil.com%2Fa.png"), false);
  assert.equal(isSafeMediaUrl("/v1/media/local?path=C%3A%2Ffoo%2Fscript.js"), false);
  assert.equal(isSafeMediaUrl("/v1/media/local?path=output%2Fa.png#frag"), false);
  assert.equal(isSafeMediaUrl("https://evil.com/a.png"), false);
  assert.equal(isSafeMediaUrl("javascript:alert(1)"), false);
});

test("backticked PNG paths render as images in standalone lines and inline code", () => {
  const document = makeDom();
  const ctx = vm.createContext({ document, window: {} });
  vm.runInContext(
    read("assets/thread_media.js") + "\n" +
    section("function isSafeMediaUrl(", "function isValidThreadLinkId(") + "\n" +
    section("function appendInlineRich(", "// 1. Compact Auto pill:"),
    ctx
  );

  const root1 = document.createElement("div");
  ctx.window.fwRenderRichText(root1, "`C:/work/demo/output/foo.png`");
  const thumb1 = root1.children[0].children[0];
  assert.equal(thumb1.tag, "button");
  assert.equal(thumb1.className, "fw-media-thumb");
  assert.equal(thumb1.children[0].src, "/v1/media/local?path=C%3A%2Fwork%2Fdemo%2Foutput%2Ffoo.png");

  const root2 = document.createElement("div");
  ctx.window.fwRenderRichText(root2, "`output/bar.png`");
  const thumb2 = root2.children[0].children[0];
  assert.equal(thumb2.tag, "button");
  assert.equal(thumb2.children[0].src, "/v1/media/local?path=output%2Fbar.png");

  const root3 = document.createElement("div");
  ctx.window.fwRenderRichText(root3, "Saved `output/chart.png` and ran `npm test`.");
  const pChildren = root3.children[0].children;
  const imgBtn = pChildren.find((n) => n && n.tag === "button" && n.className === "fw-media-thumb");
  const codeEl = pChildren.find((n) => n && n.tag === "code");
  assert.ok(imgBtn, "inline backticked PNG should render as thumbnail");
  assert.equal(imgBtn.children[0].src, "/v1/media/local?path=output%2Fchart.png");
  assert.ok(codeEl, "non-image inline code should remain <code>");
  assert.equal(codeEl.textContent, "npm test");

  const root4 = document.createElement("div");
  ctx.window.fwRenderRichText(root4, "`output/a.png` and `output/b.png`");
  const thumbs = root4.children[0].children.filter((n) => n && n.className === "fw-media-thumb");
  assert.equal(thumbs.length, 2);
});

test("markdown image renderers never emit unauthenticated raw img for /v1/uploads/ or /v1/media/local", () => {
  const document = makeDom();
  const ctx = vm.createContext({ document, window: {} });
  vm.runInContext(
    section("function isSafeMediaUrl(", "function isValidThreadLinkId(") + "\n" +
    section("function appendInlineRich(", "// 1. Compact Auto pill:"),
    ctx
  );

  const root = document.createElement("div");
  ctx.window.fwRenderRichText(root, "![Attached image](/v1/uploads/att-demo_1.png)");
  assert.equal(root.children[0].children[0].nodeType, 3);
  assert.equal(root.children[0].children[0].text, "[image: Attached image]");
  const dataRoot = document.createElement("div");
  ctx.window.fwRenderRichText(dataRoot, "![Inline](data:image/png;base64,iVBORw0KGgo=)");
  assert.equal(dataRoot.children[0].children[0].className, "fw-md-media");
  assert.equal(dataRoot.children[0].children[0].children[0].tag, "img");
  ctx.window.__fwIsSafeMediaUrl = ctx.isSafeMediaUrl;
  vm.runInContext(section('<script id="fwT3MarkdownRendererScript">', "</script>").replace(/^[^>]+>/, ""), ctx);
  const markup = ctx.window.renderFwMarkdown("![Photo](/api/uploads/att-demo_1.png)");
  assert.doesNotMatch(markup, /<img/i);
  assert.match(markup, /<fw-local-image data-path="\/api\/uploads\/att-demo_1\.png">Photo<\/fw-local-image>/);
});

test("ensureConversationThread surfaces real POST /v1/threads error instead of generic message", async () => {
  const snippet = section(
    "    let slowLocalId = \"\";",
    "    if (!createdThread) {"
  );

  async function runCreate(requestThreadCreate) {
    const fnSrc = `(async () => {
      const pendingRow = { isConnected: true };
      const finishChoice = null;
      const isSlowLink = false, clarify = false, createWithPrompt = false;
      const activeThreadId = "t1";
      const cur = "t1";
      const window = { __fwActiveChatThreadId: "t1" };
      const autoTitle = "Title";
      const project_id = "";
      const allThreads = [];
      let createdThread = null;
      ${snippet}
      return createdThread;
    })()`;
    return vm.runInNewContext(fnSrc, { requestThreadCreate });
  }

  await assert.rejects(
    runCreate(async () => ({ ok: false, status: 500, json: async () => ({ error: { message: "disk full" } }) })),
    /disk full/
  );
  await assert.rejects(
    runCreate(async () => ({ ok: false, status: 503, json: async () => ({ error: { code: "E_BUSY" } }) })),
    /E_BUSY/
  );
  await assert.rejects(
    runCreate(async () => ({ ok: false, status: 502, json: async () => { throw new Error("bad json"); } })),
    /HTTP 502/
  );
  await assert.rejects(
    runCreate(async () => { throw new Error("network timeout"); }),
    /network timeout/
  );
  await assert.rejects(
    runCreate(async () => null),
    /Could not create thread/
  );
});

test("restoreOrStashDetachedAttachments includes failure reason in system bubble", () => {
  const fnBody = section(
    "      const restoreOrStashDetachedAttachments = (items, failedPromptText, reason) => {",
    "      if (adhocSend) {"
  );
  const entries = [];
  const document = makeDom();
  const ctx = vm.createContext({
    document,
    window: {},
    isSameComposerThread: () => false,
    draft: { value: "other draft" },
    inline: { value: "" },
    state: { attachments: [], attachmentUploads: 0 },
    renderAttachments: () => {},
    failedRecoveries: new Map(),
    MAX_FAILED_ATTACHMENT_RECOVERIES: 5,
    addEntry: (role, label, text) => {
      const row = document.createElement("div");
      entries.push({ role, label, text, row });
      return { row };
    }
  });
  vm.runInContext(fnBody + "\nglobalThis.restoreOrStashDetachedAttachments = restoreOrStashDetachedAttachments;", ctx);

  ctx.restoreOrStashDetachedAttachments([], "hello", "HTTP 503");
  assert.equal(entries[0].text, "Prompt was not sent (HTTP 503). ");

  ctx.restoreOrStashDetachedAttachments([], "hello");
  assert.equal(entries[1].text, "Prompt was not sent. ");

  ctx.restoreOrStashDetachedAttachments([{ name: "shot.png" }], "hello", "disk full");
  assert.equal(entries[2].text, "Send failed (disk full); kept separate from your current draft: shot.png ");

  const catchBlock = section(
    "} catch (err) {\n          if (!opts?.queued && !userEntry.row.isConnected) {",
    "          return fail(err.message || \"Could not create thread\");"
  );
  assert.match(catchBlock, /restoreOrStashDetachedAttachments\(detachedAttachments,\s*promptText,\s*err\?\.message\)/);
});
