import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";

const { JSDOM } = createRequire(new URL("../desktop/package.json", import.meta.url))("jsdom");
const tick = () => new Promise(resolve => setImmediate(resolve));
const reply = data => ({ ok: true, json: async () => data });
function fixture(t, deferCards = false) {
  const { window: w } = new JSDOM("<article></article>", { url: "https://test.invalid", runScripts: "outside-only" });
  t.after(() => w.close());
  w.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  w.HTMLDialogElement.prototype.close = function () { this.open = false; this.dispatchEvent(new w.Event("close")); };
  w.HTMLMediaElement.prototype.load = () => {};
  Object.assign(w, { TextEncoder, TextDecoder });
  w.routes = { V1_ROUTES: { getMediaProbe: "/v1/media/probe", postPreviewHtmlPrepare: "/v1/preview/html/prepare" } };
  for (const name of ["thread_documents", "media_lightbox", "media_players", "artifact_cards",
    "html_preview_card", "thread_media", "rich_text_markdown"]) {
    const js = readFileSync(new URL("../web/assets/" + name + ".js", import.meta.url), "utf8");
    if (deferCards && name === "thread_documents") {
      Object.defineProperty(w.document, "currentScript", { configurable: true, value: w.document.createElement("script") });
      w.eval(js);
      delete w.document.currentScript;
      continue;
    }
    w.eval(js.replaceAll('import("./generated/v1-routes.js")', "window.routes"));
  }
  const bundle = readFileSync(new URL("../web/assets/bundles/ux-polish-wave/01-is-safe-media-url.js", import.meta.url), "utf8");
  w.eval(bundle.slice(0, bundle.indexOf("// 1. Compact Auto")) + "})();");
  const root = w.document.querySelector("article");
  const click = title => [...w.document.querySelectorAll("button")].find(b => b.textContent === title).click();
  return { w, root, click };
}

test("SVG stays in img, gallery keys clamp zoom, reset and restore focus", t => {
  const { w, root } = fixture(t);
  w.fwRenderRichText(root, "![a](/repo/a.svg) ![b](/repo/b.png)");
  assert.equal(root.querySelectorAll("img").length, 2);
  assert.equal(root.querySelector("svg,object,embed"), null);
  const thumb = root.querySelector("button");
  thumb.click();
  const dialog = w.document.querySelector("dialog");
  const key = key => dialog.dispatchEvent(new w.KeyboardEvent("keydown", { key }));
  const image = dialog.querySelector("img");
  assert.match(dialog.textContent, /Copy SVG source/);
  for (let i = 0; i < 20; i++) key("+");
  assert.match(image.style.transform, /scale\(4\)/);
  for (let i = 0; i < 20; i++) key("-");
  assert.match(image.style.transform, /scale\(0.5\)/);
  key("ArrowRight");
  assert.match(image.src, /b.png$/);
  key("ArrowLeft");
  assert.match(image.src, /a.svg$/);
  const stage = image.parentNode;
  stage.setPointerCapture = () => {};
  stage.onpointerdown({ clientX: 2, clientY: 3 });
  stage.onpointermove({ clientX: 12, clientY: 23 });
  assert.match(image.style.transform, /10px,20px/);
  key("0");
  assert.match(image.style.transform, /0px,0px.*scale\(1\)/);
  key("=");
  assert.match(image.style.transform, /scale\(1.25\)/);
  stage.onpointerdown({ pointerId: 1, clientX: 0, clientY: 0 });
  stage.onpointerdown({ pointerId: 2, clientX: 10, clientY: 0 });
  stage.onpointermove({ pointerId: 2, clientX: 20, clientY: 0 });
  assert.match(image.style.transform, /scale\(2.5\)/);
  assert.equal(w.fwLightbox.active(thumb), true);
  dialog.click();
  assert.equal(w.fwLightbox.active(thumb), false);
  thumb.click();
  w.document.querySelector("dialog").dispatchEvent(new w.KeyboardEvent("keydown", { key: "Escape" }));
  assert.equal(w.document.activeElement, thumb);
});

test("local downloads request attachment disposition and untrusted paths never mount", async t => {
  const { w, root } = fixture(t);
  let request;
  w.fwPrivateFetch = async url => { request = url; return { ok: false }; };
  for (const raw of ["../a.mp4", "https://evil.invalid/a.svg", "//a/b.pdf", "file://host/a.wav"]) {
    assert.equal(w.fwThreadMedia.append(root, raw), false);
  }
  w.fwThreadMedia.append(root, "output/name.svg");
  root.querySelector(".fw-media-download").click();
  await tick();
  assert.equal(request, "/v1/media/local?path=output%2Fname.svg&download=1");
});

for (const [ext, kind] of [["mp4", "video"], ["ogg", "audio"], ["pdf", "pdf"]]) {
  test(kind + " probes metadata before mounting local controls", async t => {
    const { w, root } = fixture(t);
    const calls = [];
    w.fwPrivateFetch = async url => {
      calls.push(url);
      return reply({ ok: true, kind, bytes: 256, duration_ms: 75000, page_count: 4 });
    };
    w.fwRenderRichText(root, "[clip](/work/a." + ext + ")");
    await tick();
    assert.deepEqual(calls, ["/v1/media/probe?path=%2Fwork%2Fa." + ext]);
    assert.match(root.textContent, /256 B/);
    if (kind === "pdf") {
      assert.equal(root.querySelector("details").open, false);
      assert.match(root.textContent, /4 pages/);
      assert.equal(root.querySelector("iframe"), null);
    } else {
      const player = root.querySelector(kind);
      assert.equal(player.controls, true);
      assert.equal(player.preload, "metadata");
      assert.equal(player.getAttribute("src"), "/v1/media/local?path=%2Fwork%2Fa." + ext);
      assert.match(root.textContent, /1:15/);
    }
  });
}

test("CSV bounds include header, quoted delimiters and literal markup survive raw toggle", t => {
  const { w, root, click } = fixture(t);
  const raw = Array(220).fill('"a,b",<img>,old,' + "x,".repeat(30)).join("\n");
  w.fwArtifacts.inline(root, "csv", raw);
  const grid = root.querySelector("table");
  assert.equal(grid.rows.length, 200);
  assert.equal(grid.rows[0].cells.length, 24);
  assert.equal(grid.rows[0].cells[0].textContent, "a,b");
  assert.equal(root.querySelector("img"), null);
  click("Raw");
  assert.equal(grid.hidden, true);
  assert.equal(root.querySelector("pre").textContent, raw);
});

test("diff fences, JSON, workspace markdown and path line highlights use inert DOM", async t => {
  const { w, root } = fixture(t);
  w.fwRenderRichText(root, ["```diff", "@@ line", "+<script>", "-old", "```"].join("\n"));
  for (const style of ["add", "remove", "hunk"]) assert.ok(root.querySelector("." + style));
  w.fwArtifacts.inline(root, "json", '{"a":1}');
  assert.match(root.textContent, /"a": 1/);
  w.fwFetchWorkspaceFile = async () => reply({ ok: true, content: "# Heading\n<svg>" });
  w.fwThreadMedia.documentLink(root, "/repo/test.md", "doc");
  w.fwThreadMedia.standalone(root, "/repo/file.js:2");
  for (const card of root.querySelectorAll("details:not([open])")) {
    card.open = true;
    card.dispatchEvent(new w.Event("toggle"));
  }
  await tick();
  assert.equal(root.querySelector("mark").textContent, "<svg>");
  assert.equal(root.querySelector("h1").textContent, "Heading");
  assert.equal(root.querySelector("svg,script"), null);
});

test("workspace HTML accepts only prepared CSP, presets and fullscreen survive reload refusal", async t => {
  const { w, root, click } = fixture(t);
  const calls = [];
  let srcdoc = w.__fwBuildSandboxedSrcdoc("<p>safe</p>");
  w.fwPrivateFetch = async (url, init) => {
    calls.push([url, JSON.parse(init.body)]);
    return reply({ ok: true, sandbox: "allow-scripts", srcdoc, source: "<p>source</p>" });
  };
  w.fwThreadMedia.standalone(root, "/repo/page.htm");
  await tick();
  assert.equal(calls.length, 0);
  const details = root.querySelector("details");
  assert.equal(details.open, false);
  details.open = true;
  details.dispatchEvent(new w.Event("toggle"));
  await tick();
  assert.equal(calls.length, 1);
  assert.deepEqual(calls[0], ["/v1/preview/html/prepare", { title: "page.htm", path: "/repo/page.htm" }]);
  const frame = root.querySelector("iframe");
  assert.equal(new URL(frame.src).pathname, "/assets/preview-frame.html");
  assert.equal(frame.getAttribute("sandbox"), "allow-scripts");
  assert.equal(frame.getAttribute("referrerpolicy"), "no-referrer");
  for (const width of ["390px", "768px", "100%"]) { click(width); assert.equal(frame.style.width, width); }
  click("Fullscreen");
  assert.ok(frame.closest("dialog"));
  click("Close");
  srcdoc = "<html><script>unvalidated()</script></html>";
  click("Reload");
  await tick();
  assert.equal(frame.hasAttribute("src"), false);
  assert.match(root.querySelector('[role="status"]').textContent, /could not be validated/);
});

test("an older successful prepare cannot revive a rejected reload", async t => {
  const { w, root, click } = fixture(t);
  const pending = Promise.withResolvers();
  w.fwPrivateFetch = () => pending.promise;
  w.fwHtmlPreview.render(root, { html: "<p>original</p>" });
  await tick();
  w.fwPrivateFetch = async () => reply({ ok: false });
  click("Reload");
  await tick();
  pending.resolve(reply({ ok: true, sandbox: "allow-scripts", srcdoc: w.__fwBuildSandboxedSrcdoc("<p>old</p>") }));
  await tick();
  assert.equal(root.querySelector("iframe").hasAttribute("src"), false);
});

test("workspace links keep labels and fetch once on expansion, with inert Markdown and downloads", async t => {
  const { w, root, click } = fixture(t);
  const calls = [], raw = "# Plan\n" + "details\n".repeat(35);
  w.fwFetchWorkspaceFile = async (path, root) => { calls.push([path, root]); return reply({ ok: true, content: raw }); };
  w.fwRenderRichText(root, "[the migration plan](workspace://project/plan.md)");
  const card = root.querySelector("details");
  assert.equal(card.open, false);
  assert.match(card.textContent, /the migration plan/);
  assert.equal(card.querySelector("summary").title, "workspace://project/plan.md");
  assert.deepEqual(calls, []);
  const opened = new Promise(resolve => card.addEventListener("toggle", resolve, { once: true }));
  card.open = true;
  await opened;
  await tick();
  assert.equal(card.querySelector("h1").textContent, "Plan");
  click("Raw");
  assert.equal(card.querySelector("pre").textContent, raw);
  click("Rendered");
  assert.equal(card.querySelector("pre").hidden, true);
  let copied, saved;
  w.navigator.clipboard = { writeText: text => { copied = text; } };
  w.URL.createObjectURL = () => "blob:download";
  w.HTMLAnchorElement.prototype.click = function () { if (this.isConnected) saved = this.download; };
  click("Copy");
  click("Download");
  assert.equal(copied, raw);
  assert.equal(saved, "plan.md");
  assert.equal(w.document.querySelector("a[download]"), null);
  assert.deepEqual(calls, [["plan.md", "project"]]);
});

test("paired playback waits for expansion, retries and releases its blob on collapse", async t => {
  const { w, root, click } = fixture(t);
  let attempts = 0, revoked;
  w.fwPrivateFetch = async url => {
    if (url.includes("probe")) return reply({ ok: true, bytes: 20000000, kind: "video" });
    if (!attempts++) return { ok: false, status: 416, json: async () => ({}) };
    return { ok: true, blob: async () => new w.Blob(["test"], { type: "video/mp4" }) };
  };
  w.fwPrivateFetch.hasBearer = () => true;
  w.URL.createObjectURL = () => "blob:paired";
  w.URL.revokeObjectURL = src => { revoked = src; };
  w.fwThreadMedia.append(root, "/v1/uploads/att-example.mp4");
  await tick();
  const card = root.querySelector("details"), video = root.querySelector("video");
  assert.equal(video.hasAttribute("src"), false);
  assert.equal(attempts, 0);
  const opened = new Promise(resolve => card.addEventListener("toggle", resolve, { once: true }));
  card.open = true;
  await opened;
  await tick();
  assert.match(root.textContent, /byte range/);
  click("Retry");
  await tick();
  assert.equal(video.src, "blob:paired");
  card.open = false;
  card.dispatchEvent(new w.Event("toggle"));
  assert.equal(video.hasAttribute("src"), false);
  assert.equal(revoked, "blob:paired");
});

test("PDF uses an isolated tab and offers authenticated Download when blocked", async t => {
  const { w, root, click } = fixture(t);
  let opened, last;
  w.open = (...args) => { opened = args; return null; };
  w.URL.createObjectURL = () => "blob:pdf";
  w.HTMLAnchorElement.prototype.click = () => {};
  w.fwPrivateFetch = async url => {
    last = url;
    if (url.includes("probe")) return reply({ ok: true, kind: "pdf" });
    return { ok: true, blob: async () => new w.Blob([], { type: "application/pdf" }) };
  };
  w.fwThreadMedia.append(root, "/v1/uploads/att-a.pdf");
  await tick();
  click("Preview PDF");
  await tick();
  assert.deepEqual(opened, ["blob:pdf", "_blank", "noopener,noreferrer"]);
  assert.match(root.querySelector('[role="status"]').textContent, /Download/);
  click("Download");
  await tick();
  assert.match(last, /&download=1$/);
});

test("legacy HTML validation sends raw HTML only after prepare is unavailable", async t => {
  const { w, root } = fixture(t);
  const calls = [];
  w.fwPrivateFetch = async (url, init) => {
    calls.push([url, init.body]);
    return calls.length === 1 ? { status: 501 } : reply({ ok: true });
  };
  w.fwHtmlPreview.render(root, { html: "<p>safe</p>" });
  await tick();
  assert.equal(calls[1][0], "/v1/preview/html/validate");
  assert.equal(calls[1][1], JSON.parse(calls[0][1]).html);
  assert.equal(new URL(root.querySelector("iframe").src).pathname, "/assets/preview-frame.html");
  assert.match(root.querySelector("small").textContent, / B$/);
  assert.equal(root.querySelector("[aria-pressed]").getAttribute("aria-pressed"), "false");
});

test("fences without the artifact module remain plain code", t => {
  const { w, root } = fixture(t);
  delete w.fwArtifacts;
  w.fwRenderRichText(root, ["\x60\x60\x60md", "<svg>", "\x60\x60\x60"].join("\n"));
  assert.equal(root.querySelector("pre code").textContent, "<svg>");
});

test("document dialogs render structured cards and expand and center long line targets", async t => {
  const { w, root } = fixture(t);
  const ui = w.fwThreadDocuments;
  w.fwFetchWorkspaceFile = async path => reply({ ok: true, content:
    path.endsWith(".json") ? '{"value":42}' : "first\nsecond\n" + "more\n".repeat(31) });
  await ui.viewDocument(root, { path: "/repo/results.json" }, ui);
  assert.match(w.document.querySelector("dialog details pre").textContent, /"value": 42/);
  w.document.querySelector("dialog").close();
  let centered;
  w.HTMLElement.prototype.scrollIntoView = function (options) { centered = [this, options.block]; };
  await ui.viewDocument(root, { path: "/repo/a.js", line: 2 }, ui);
  const card = w.document.querySelector("dialog details");
  assert.equal(card.open, true);
  assert.deepEqual(centered, [card.querySelector("mark"), "center"]);
  assert.equal(card.querySelector("mark").textContent, "second");
  w.document.querySelector("dialog").close();
});

test("all supported upload suffixes reach the local media route", t => {
  const { w } = fixture(t);
  for (const ext of ["png", "svg", "mp4", "webm", "mov", "mp3", "wav", "ogg", "oga", "opus", "m4a", "pdf"]) {
    const path = "/v1/uploads/att-example." + ext;
    assert.equal(w.__fwIsSafeMediaUrl(path), true);
    assert.equal(w.fwThreadMedia.canRender(path), true);
    assert.equal(w.__fwMediaImageSource(path), w.fwThreadMedia.localMediaUrl(path));
  }
});

test("pending Markdown players deduplicate metadata and show probe refusals", async t => {
  const { w, root } = fixture(t, true);
  const id = "att-demo.mp4";
  w.fwPrivateFetch = async () => reply({ ok: false, refusal_reason: "media_too_large" });
  assert.equal(w.fwThreadMedia.withUploads("demo", [{ upload_id: id }]), "demo");
  w.fwRenderRichText(root, "[demo](/v1/uploads/" + id + ")");
  assert.equal(root.querySelectorAll("details").length, 0);
  w.fwThreadMedia.appendMetadataUploads(root, { metadata: { upload_ids: [id] } });
  await tick();
  assert.equal(root.querySelectorAll("details").length, 1);
  assert.match(root.textContent, /exceeds the preview size limit/);
});
