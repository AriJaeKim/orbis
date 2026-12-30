import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";

const { JSDOM } = createRequire(new URL("../desktop/package.json", import.meta.url))("jsdom");
const tick = () => new Promise(resolve => setImmediate(resolve));
const reply = data => ({ ok: true, json: async () => data });
function fixture(t) {
  const { window: w } = new JSDOM("<article></article>", { url: "https://test.invalid", runScripts: "outside-only" });
  t.after(() => w.close());
  w.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  w.HTMLDialogElement.prototype.close = function () { this.open = false; this.dispatchEvent(new w.Event("close")); };
  Object.assign(w, { TextEncoder, TextDecoder });
  w.routes = { V1_ROUTES: { getMediaProbe: "/v1/media/probe", postPreviewHtmlPrepare: "/v1/preview/html/prepare" } };
  for (const name of ["thread_documents", "media_lightbox", "media_players", "artifact_cards",
    "html_preview_card", "thread_media", "rich_text_markdown"]) {
    const js = readFileSync(new URL("../web/assets/" + name + ".js", import.meta.url), "utf8");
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
  key("Escape");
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
  assert.deepEqual(calls[0], ["/v1/preview/html/prepare", { title: "page.htm", path: "/repo/page.htm" }]);
  const frame = root.querySelector("iframe");
  assert.equal(frame.srcdoc, srcdoc);
  assert.equal(frame.getAttribute("referrerpolicy"), "no-referrer");
  for (const width of ["390px", "768px", "100%"]) { click(width); assert.equal(frame.style.width, width); }
  click("Fullscreen");
  assert.ok(frame.closest("dialog"));
  click("Close");
  srcdoc = "<html><script>unvalidated()</script></html>";
  click("Reload");
  await tick();
  assert.equal(frame.hasAttribute("srcdoc"), false);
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
  assert.equal(root.querySelector("iframe").hasAttribute("srcdoc"), false);
});
