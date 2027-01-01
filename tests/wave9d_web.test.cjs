const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const vm = require("node:vm");
const read = path => readFileSync(require.resolve("../web/" + path), "utf8");
const html = require("./support/web_page.cjs").dashboardPage();
function section(start, end) {
  const i = html.indexOf(start), j = html.indexOf(end, i);
  assert.ok(i >= 0 && j > i);
  return html.slice(i, j);
}

function dom(fetchImpl) {
  let scrollCalls = 0;
  const element = tag => {
    const listeners = {};
    return {
      tag, children: [], isConnected: true, setAttribute() {}, showModal() { this.open = true; },
      remove() { this.removed = true; this.isConnected = false; },
      fire(type) { return listeners[type]?.(); },
      replaceWith(text) { this.replaced = text; },
      focus() { this.focused = true; },
      close() { this.open = false; listeners.close?.(); },
      click() { return listeners.click?.(); },
      scrollIntoView() { this.scrolled = true; scrollCalls += 1; },
      append(...nodes) { for (const node of nodes) this.appendChild(node); },
      appendChild(node) {
        if (typeof node === "object") node.parentNode = this;
        this.children.push(node);
      },
      addEventListener(type, callback) { listeners[type] = callback; },
      set innerHTML(_) { assert.fail("Document previews must use text nodes"); }
    };
  };
  const document = { createElement: element, createTextNode: String, body: element("body") };
  const calls = [];
  const fetchOptions = [];
  const observers = new Set();
  class MutationObserver {
    constructor(callback) { this.callback = callback; }
    observe() { observers.add(this); }
    disconnect() { observers.delete(this); }
  }
  const context = vm.createContext({ TextDecoder, AbortController, document, window: { MutationObserver }, fwPrivateFetch: async (url, options) => {
    calls.push(url);
    fetchOptions.push(options);
    if (fetchImpl) return fetchImpl(url, options);
    return { ok: true, json: async () => ({ ok: true, content: "first\n<script>alert(1)</script>\nlast" }) };
  } });
  vm.runInContext(section("window.fwFetchWorkspaceFile =", "// Keep the connected private bearer") +
    read("assets/thread_documents.js") + "\n" +
    read("assets/thread_media.js") + "\n" +
    section("function appendInlineRich(", "window.fwRenderRichText ="), context);
  return { ...context, calls, fetchOptions, observers, getScrollCalls: () => scrollCalls };
}

function deferred() {
  let resolve, reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

test("chat document click requests the scoped preview and jumps to literal text", async () => {
  const { document, appendInlineRich, calls, fetchOptions, getScrollCalls } = dom();
  const root = document.createElement("div");
  appendInlineRich(root, "[map](file:///C:/my%20repo/.fleet-watch/ARCHITECTURE_MAP.md:2)");
  assert.equal(calls.length, 0);
  const button = root.children[0];
  assert.equal(button.tag, "button");
  await button.click();
  assert.deepEqual(calls, ["/v1/workspace/file?path=C%3A%2Fmy%20repo%2F.fleet-watch%2FARCHITECTURE_MAP.md"]);
  assert.equal(fetchOptions[0].cache, "no-store");
  assert.equal(fetchOptions[0].signal.aborted, false);
  const mark = document.body.children[0].children[2].children[1];
  assert.equal(mark.textContent, "<script>alert(1)</script>");
  assert.equal(mark.scrolled, true);
  assert.equal(getScrollCalls(), 1);
});

test("closing a document preview before fetch resolves aborts with zero post-close work", async () => {
  const pendingFetch = deferred();
  let jsonCalls = 0;
  const { document, appendInlineRich, fetchOptions, getScrollCalls } = dom(() => pendingFetch.promise);
  const root = document.createElement("div");
  appendInlineRich(root, "[map](file:///C:/repo/notes.md:2)");
  const button = root.children[0];
  const pending = button.click();
  const dialog = document.body.children[0];
  const [closeBtn, , body] = dialog.children;
  assert.equal(fetchOptions[0].signal.aborted, false);
  closeBtn.click();
  assert.equal(fetchOptions[0].signal.aborted, true);
  assert.equal(dialog.removed, true);
  assert.equal(button.focused, true);
  pendingFetch.resolve({
    ok: true,
    json: async () => { jsonCalls += 1; return { ok: true, content: "one\ntwo\nthree" }; }
  });
  await pending;
  assert.equal(jsonCalls, 0);
  assert.equal(body.textContent, "Loading…");
  assert.equal(body.children.length, 0);
  assert.equal(getScrollCalls(), 0);
});

test("removing a document source aborts the preview without refocusing a detached button", async () => {
  const fetch = deferred();
  const { document, appendInlineRich, fetchOptions, observers } = dom(() => fetch.promise);
  const root = document.createElement("div");
  appendInlineRich(root, "[map](file:///C:/repo/notes.md)");
  const button = root.children[0];
  const pending = button.click();
  button.remove();
  for (const observer of observers) observer.callback();
  assert.equal(fetchOptions[0].signal.aborted, true);
  assert.equal(document.body.children[0].removed, true);
  assert.equal(button.focused, undefined);
  assert.equal(observers.size, 0);
  fetch.resolve({ ok: false });
  await pending;
});

test("closing a document preview during json parse skips detached writes and scroll", async () => {
  const pendingJson = deferred();
  const jsonEntered = deferred();
  let jsonStarted = 0;
  const { document, appendInlineRich, fetchOptions, getScrollCalls } = dom(async () => ({
    ok: true,
    json: () => { jsonStarted += 1; jsonEntered.resolve(); return pendingJson.promise; }
  }));
  const root = document.createElement("div");
  appendInlineRich(root, "[map](file:///C:/repo/notes.md:2)");
  const button = root.children[0];
  const pending = button.click();
  await jsonEntered.promise;
  assert.equal(jsonStarted, 1);
  const dialog = document.body.children[0];
  const [closeBtn, , body] = dialog.children;
  closeBtn.click();
  assert.equal(fetchOptions[0].signal.aborted, true);
  pendingJson.resolve({ ok: true, content: "one\ntwo\nthree", truncated: true });
  await pending;
  assert.equal(body.textContent, "Loading…");
  assert.equal(body.children.length, 0);
  assert.equal(getScrollCalls(), 0);
});

test("closing a document preview before fetch error does not write to detached body", async () => {
  const pendingFetch = deferred();
  const { document, appendInlineRich, fetchOptions, getScrollCalls } = dom(() => pendingFetch.promise);
  const root = document.createElement("div");
  appendInlineRich(root, "[map](file:///C:/repo/notes.md:2)");
  const button = root.children[0];
  const pending = button.click();
  const dialog = document.body.children[0];
  const [closeBtn, , body] = dialog.children;
  closeBtn.click();
  assert.equal(fetchOptions[0].signal.aborted, true);
  pendingFetch.reject(new Error("aborted"));
  await pending;
  assert.equal(body.textContent, "Loading…");
  assert.equal(body.children.length, 0);
  assert.equal(getScrollCalls(), 0);
});

test("fwFetchWorkspaceFile omits signal when not provided and preserves error text while open", async () => {
  const { window, document, appendInlineRich, fetchOptions } = dom(async () => { throw new Error("denied"); });
  await assert.rejects(() => window.fwFetchWorkspaceFile("a.md", "root-1"));
  assert.equal(fetchOptions[0].cache, "no-store");
  assert.equal("signal" in fetchOptions[0], false);
  const root = document.createElement("div");
  appendInlineRich(root, "[map](file:///C:/repo/notes.md:2)");
  await root.children[0].click();
  assert.equal(document.body.children[0].children[2].textContent, "Document unavailable or blocked by file policy.");
});

test("unsafe paths never create document buttons", () => {
  const { window } = dom();
  for (const path of ["file:///C:/repo/%2e%2e/a.md", "C:/repo/.codex/a.md", "//host/a.md",
    "C:/repo/a.txt:stream.md", "/a.md:0", "javascript:foo.md", "/doc.svg"]) {
    assert.equal(window.fwThreadMedia.documentLink(null, path, "doc"), false, path);
  }
});

test("saved generated media renders through the authenticated raster route on every render", () => {
  const { document, appendInlineRich } = dom();
  for (let i = 0; i < 2; i++) {
    const root = document.createElement("div");
    appendInlineRich(root, "![Generated image](C:/state/media/abc.png)");
    assert.equal(root.children[0].children[0].src, "/v1/media/local?path=C%3A%2Fstate%2Fmedia%2Fabc.png");
  }
});

test("real home paths and legacy %USERPROFILE% image links render through the raster route", () => {
  const { document, window, appendInlineRich } = dom();
  const users = ["C:", "Users", "demo"].join("/");
  const cases = [
    ["![shot](" + users + "/Documents/Yura/a.png)", "C%3A%2FUsers%2Fdemo%2FDocuments%2FYura%2Fa.png"],
    ["![shot](file:///" + users + "/Documents/Yura/a.png)", "C%3A%2FUsers%2Fdemo%2FDocuments%2FYura%2Fa.png"],
    ["![shot](%USERPROFILE%/Documents/Yura/a%20b.png)", "%25USERPROFILE%25%2FDocuments%2FYura%2Fa%20b.png"],
    ["`%userprofile%\\Documents\\Yura\\a.png`", "%25USERPROFILE%25%2FDocuments%2FYura%2Fa.png"],
  ];
  for (const [text, encoded] of cases) {
    const root = document.createElement("div");
    appendInlineRich(root, text);
    assert.equal(root.children[0]?.children[0]?.src, "/v1/media/local?path=" + encoded, text);
  }
  for (const bad of ["%USERPROFILE%/../x.png", "%USERPROFILE%/C:/x.png", "%USERPROFILE%//host/x.png",
    "%USERPROFILE%/a.svg"]) {
    assert.equal(window.fwThreadMedia.append(null, bad, "x"), false, bad);
  }
});

test("sent photos use portable IDs and inline fallback bytes stay out of saved messages", () => {
  const { document, window, appendInlineRich } = dom();
  const root = document.createElement("div");
  const attachments = [{ name: "x](bad)", upload_id: "att-one.png" }, { upload_id: "att-../../x.png" },
    { upload_id: "att-file.pdf" }, { data_url: "data:image/jpeg;base64,YQ==" }, { data_url: "data:image/svg+xml;base64,YQ==" }];
  const message = window.fwThreadMedia.withUploads("photo", attachments);
  assert.equal(message, "photo\n\n![Attached image](/v1/uploads/att-one.png)");
  appendInlineRich(root, message.split("\n\n")[1]);
  window.fwThreadMedia.appendInlineUploads(root, attachments);
  assert.deepEqual(root.children.filter(b => b.className === "fw-media-thumb").map(b => b.children[0].src), [
    "/v1/media/local?path=%2Fv1%2Fuploads%2Fatt-one.png", attachments[3].data_url
  ]);
});

test("connected thumbnails request private media immediately, including uploads", async () => {
  const { document, window, calls, fwPrivateFetch } = dom(async () => ({
    ok: true, headers: { get: () => "image/jpeg; charset=binary" }, blob: async () => "photo"
  }));
  window.fwPrivateFetch = fwPrivateFetch;
  fwPrivateFetch.hasBearer = () => true;
  const released = [];
  vm.runInNewContext(read("assets/thread_documents.js") + "\n" + read("assets/thread_media.js"), { document, window, fwPrivateFetch,
    URL: { createObjectURL: bytes => "blob:" + bytes, revokeObjectURL: url => released.push(url) } });
  const root = document.createElement("div");
  for (const ref of ["uploads/att-one.jpg", "output/sample.jpg"]) window.fwThreadMedia.append(root, ref, "preview");
  assert.deepEqual(calls, ["/v1/media/local?path=%2Fv1%2Fuploads%2Fatt-one.jpg", "/v1/media/local?path=output%2Fsample.jpg"]);
  const images = root.children.filter(b => b.className === "fw-media-thumb").map(b => b.children[0]);
  assert.equal(images.length, 2);
  for (const image of images) {
    assert.equal(image.loading, "eager");
    assert.equal(image.src, undefined);
  }
  await new Promise(setImmediate);
  for (const image of images) { assert.equal(image.src, "blob:photo"); image.fire("load"); }
  assert.deepEqual(released, []);
  assert.equal(calls.length, 2);
});

test("private media retries with a same-origin authenticated fetch and releases its object URL", async () => {
  const { document, window, calls, ...context } = dom(async () => ({
    ok: true, headers: { get: () => "image/png" }, blob: async () => "bytes"
  }));
  const revoked = [];
  const sandbox = vm.createContext({ document, window, fwPrivateFetch: context.fwPrivateFetch,
    URL: { createObjectURL: bytes => "blob:" + bytes, revokeObjectURL: url => revoked.push(url) } });
  vm.runInContext(read("assets/thread_media.js"), sandbox);
  const root = document.createElement("div");
  window.fwThreadMedia.append(root, "file:///C:/repo/a%20b.png", "preview");
  const img = root.children[0].children[0];
  await img.fire("error");
  assert.deepEqual(calls, ["/v1/media/local?path=C%3A%2Frepo%2Fa%20b.png"]);
  assert.equal(img.src, "blob:bytes");
  img.fire("load");
  assert.deepEqual(revoked, []);
});

test("agent image paths handle workspace names, relative files, and standalone paths without remote requests", () => {
  const { document, window, appendInlineRich } = dom();
  const root = document.createElement("div");
  appendInlineRich(root, "![x](workspace://repo/images/photo.jpg)");
  appendInlineRich(root, "![x](./images/photo.webp)");
  assert.ok(window.fwThreadMedia.standalone(root, "C:\\workspace\\a b.png"));
  assert.ok(window.fwThreadMedia.standalone(root, "output/imagegen/chart.png"));
  assert.deepEqual(root.children.filter(b => b.className === "fw-media-thumb").map(b => b.children[0].src),
    ["workspace://repo/images/photo.jpg", "images/photo.webp", "C:/workspace/a b.png", "output/imagegen/chart.png"]
      .map(path => "/v1/media/local?path=" + encodeURIComponent(path)));
  for (const path of ["file://host/share.png", "//host/share.png", "/v1/uploads/../secret.png",
    "workspace://repo/%2e%2e/x.png", "https://bad/a.jpg", "file:///bad%zz.png", "x.svg"]) {
    assert.equal(window.fwThreadMedia.append(root, path, "bad"), false, path);
  }
  // Opened threads render through the chat transcript; the inspector renders its own message list.
  assert.match(html, /window\.fwRenderRichText\(body, message\)/);
  assert.match(html, /window\.fwRenderRichText\(mb, txt\)/);
});

test("decision engine off routes Auto to a selected provider and preserves explicit pins", () => {
  const code = section('const direct = $("orchDecision")?.value;', "const clarifyOn = getAskClarify()");
  const run = (provider, direct, submitOpts = { livePrompt: "prompt" }) => vm.runInNewContext("(function(){" + code + "return sel;})()", {
    sel: { provider, routed: true }, submitOpts,
    $: id => id === "orchDecision" ? { value: direct } : { options: ["Codex", "Bonsai", "Ollama"].map(value => ({ value })) }
  });
  assert.equal(run("Auto", "Codex").provider, "Codex");
  assert.equal(run("Auto", "Codex").routed, null);
  assert.equal(run("Auto", "").provider, "Auto");
  assert.equal(run("Claude", "Codex").provider, "Claude");
  assert.equal(run("Auto", "removed").ok, false);
  const providerCode = section('if (sel.provider === "Auto") return "auto";', 'model: (() => {');
  const metaCode = section('$("composerOutputMeta").textContent = "Live Prompter · Running', '$("composerOutputBody")');
  for (const direct of ["Codex", "Ollama", "Bonsai"]) {
    const sel = run("Auto", direct, { adhoc: true });
    assert.equal(sel.provider, direct);
    assert.equal(sel.routed, null);
    const payload = vm.runInNewContext("({provider: (() => {" + providerCode + "})", {
      sel, window: {}, apiProfiles: new Map(), instanceIds: new Map()
    });
    assert.equal(payload.provider, direct.toLowerCase());
    const meta = {};
    vm.runInNewContext(metaCode, { sel, $: () => meta });
    assert.ok(meta.textContent.includes("(" + direct + ")"));
    assert.equal(run("Claude", direct, { adhoc: true }).provider, "Claude");
  }
  assert.equal(run("Auto", "removed", { adhoc: true }).ok, false);
});

test("direct telemetry only overrides Auto while waiting for a route", () => {
  const code = section('const direct = document.getElementById("orchDecision")', "const modelChip =");
  const label = (targetLbl, value) => vm.runInNewContext(code + "routedModel", {
    targetLbl, turn: null, window: {}, document: { getElementById: () => ({ value }) }, fwResolvedRoute: null
  });
  assert.equal(label("Claude", "Codex"), "Claude");
  assert.equal(label("Auto", "Codex"), "Codex");
  assert.equal(label("", "Ollama"), "Ollama");
  assert.equal(label("Auto", ""), "Auto · awaiting decision");
});

test("executed provider and classification explain actual direct and Auto decisions", () => {
  const code = section("function showRouteDecision(", "function syncRunningComposerButtons(")
    + section("const auto = result.routedFromAuto", 'addEntry("assistant", label, result.reply,');
  function explain(result) {
    const output = {}, live = {};
    vm.runInNewContext(code, {
      result, provName: "codex", modName: "astra", execution: { effort: result.effort },
      fwResolvedRouteLabel: (p, m, auto) => [auto ? "Auto" : "Direct", p, m].join(" "),
      $: id => id === "orchDecisionResult" ? output : live
    });
    assert.equal(live.textContent, output.textContent);
    return output.textContent;
  }
  assert.equal(explain({ routedFromAuto: false }), "Direct codex astra · Direct provider");
  assert.equal(explain({ routedFromAuto: true, attempts: [{}, {}],
    auto_classification: { category: "coding", routed_tier: "cloud", matched_rules: ["test"] } }),
    "Auto codex astra · coding · cloud · test · 2 attempts");
});

test("edited dashboard scripts compile in their original scopes", () => {
  const markers = ["orchDecisionResult", "function appendInlineRich(", "function vectorCatalogCells(",
    "function fwNormalizeRagTrace(", "const ragStatusRaw ="];
  for (const match of html.matchAll(/<script\b[^>]*>([\s\S]*?)<\/script>/gi)) {
    if (markers.some(marker => match[1].includes(marker))) new vm.Script(match[1]);
  }
});

test("a slash-prefixed drive path opens the scoped document with a line number", async () => {
  const { document, appendInlineRich, calls } = dom();
  const root = document.createElement("div");
  appendInlineRich(root, "[source](/C:/my%20repo/main.rs:2)");
  await root.children[0].click();
  assert.deepEqual(calls, ["/v1/workspace/file?path=C%3A%2Fmy%20repo%2Fmain.rs"]);
});

test("only Windows PowerShell trace output repairs misdecoded UTF-8", () => {
  const { window } = dom();
  const bad = "a\u00e2\u20ac\u201d\u65e5";
  assert.equal(window.fwThreadMedia.shellText("powershell.exe -Command Get-Content", bad), "a\u2014\u65e5");
  assert.equal(window.fwThreadMedia.shellText("pwsh.exe", bad), bad);
  assert.equal(window.fwThreadMedia.shellText("powershell", "caf\u00e9"), "caf\u00e9");
});

test("both upload URL forms resolve to the same managed file through local media", () => {
  const { document, window } = dom();
  for (const prefix of ["api", "v1"]) {
    const root = document.createElement("div");
    window.fwThreadMedia.append(root, "/" + prefix + "/uploads/att-a.png", "photo");
    assert.equal(root.children[0].children[0].src, "/v1/media/local?path=%2Fv1%2Fuploads%2Fatt-a.png");
  }
});

test("attachment lines validate mixed paths and download from the card and zoom", async () => {
  const { document, window, calls, fwPrivateFetch, observers } = dom(async () => ({
    ok: true, blob: async () => ({ type: "image/jpeg" })
  }));
  const revoked = [];
  vm.runInNewContext(read("assets/thread_documents.js") + "\n" + read("assets/thread_media.js"), {
    document, window, fwPrivateFetch, setTimeout: fn => fn(),
    URL: { createObjectURL: () => "blob:photo", revokeObjectURL: url => revoked.push(url) }
  });
  const root = document.createElement("div");
  const render = line => window.fwThreadMedia.standalone(root, line);
  for (const path of ["a.txt", "a.pdf", "a.json", "../a.png", "https://example.org/a.png"]) {
    assert.equal(render("Attached file: " + path), false);
  }
  assert.equal(root.children.length, 0);
  assert.ok(render("  aTTached File:  C:/uploads\\my photo.JPG  "));
  const [thumb, download] = root.children;
  const src = "/v1/media/local?path=C%3A%2Fuploads%2Fmy%20photo.JPG";
  assert.equal(thumb.children[0].src, src);
  assert.equal(download.textContent, "Download");
  await download.click();
  thumb.click();
  const dialog = document.body.children[1];
  await dialog.children.find(node => node.textContent === "Download").click();
  assert.deepEqual(calls, [src, src]);
  for (const link of document.body.children.filter(node => node.tag === "a")) {
    assert.equal(link.download, "my photo.jpg");
    assert.equal(link.removed, true);
  }
  assert.deepEqual(revoked, ["blob:photo", "blob:photo"]);
  assert.equal(observers.size, 1);
  dialog.close();
  assert.equal(observers.size, 0);
  assert.equal(thumb.focused, true);
  assert.equal(dialog.removed, true);
  assert.equal(dialog.children.at(-1).parentNode, thumb);
});

test("private image fetch accepts only same-origin upload and T3 image routes", async () => {
  const calls = [];
  const window = {};
  vm.runInNewContext(section("window.fwPrivateFetch =", "window.sendProjectPrompt ="), {
    window, URL, Headers, location: { origin: "https://app.example" },
    harnessBearer: true, harnessHeaders: () => ({ Authorization: "test" }),
    fetch: (path, options) => calls.push({ path, options })
  });
  for (const path of ["/v1/uploads/att-one.png", "/v1/integrations/t3/attachments/a_1"]) {
    await window.fwPrivateFetch(path);
    const { options } = calls.at(-1);
    assert.equal(options.headers.get("Authorization"), "test");
    assert.equal(options.redirect, "error");
  }
  for (const path of ["https://other.example/v1/uploads/att-one.png",
    "/v1/uploads/att-a.svg", "/v1/integrations/t3/attachments/a/b"]) {
    assert.throws(() => window.fwPrivateFetch(path), /Unexpected private API route/);
  }
});
