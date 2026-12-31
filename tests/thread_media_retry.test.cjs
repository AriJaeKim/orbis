const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { createRequire } = require("node:module");
const { JSDOM } = createRequire(require.resolve("../desktop/package.json"))("jsdom");
const read = name => readFileSync(require.resolve("../web/assets/" + name), "utf8");
const settle = () => new Promise(setImmediate);
const ok = () => ({ ok: true, headers: { get: () => "image/png" }, blob: async () => "bytes" });

function fixture(t, responses, bearer = true, IntersectionObserver) {
  const { window } = new JSDOM("<article></article>", { runScripts: "outside-only" });
  t.after(() => window.close());
  const root = window.document.querySelector("article");
  window.IntersectionObserver = IntersectionObserver;
  const signals = [], calls = [], created = [], revoked = [], timers = new Map();
  window.fwPrivateFetch = async (url, opts) => {
    signals.push(opts.signal);
    calls.push([url, opts.cache]);
    const response = responses.shift();
    if (response instanceof Error) throw response;
    return typeof response === "number" ? { ok: false, status: response } : response;
  };
  window.fwPrivateFetch.hasBearer = () => bearer;
  window.URL.createObjectURL = () => {
    const url = "blob:test-" + created.length;
    created.push(url);
    return url;
  };
  window.URL.revokeObjectURL = url => revoked.push(url);
  window.setTimeout = (fn, ms) => { timers.set(fn, ms); return fn; };
  window.clearTimeout = fn => timers.delete(fn);
  async function tick(ms) {
    assert.deepEqual([...timers.values()], [ms]);
    const [fn] = timers.keys();
    timers.delete(fn);
    fn();
    await settle();
  }
  window.eval(read("thread_documents.js"));
  window.eval(read("thread_media.js").replace('import("./generated/v1-routes.js")', "window.routes"));
  const fire = (img, type) => img.dispatchEvent(new window.Event(type));
  return { window, root, media: window.fwThreadMedia, calls, signals, timers, tick, created, revoked, fire };
}

for (const offline of [false, true]) {
  test("classic script renders T3 thumbnails immediately when route loading " + (offline ? "fails" : "succeeds"), async t => {
    const { window } = new JSDOM("<article></article>", { runScripts: "outside-only" });
    t.after(() => window.close());
    const root = window.document.querySelector("article");
    Object.defineProperty(window.document, "currentScript", { value: window.document.createElement("script") });
    const { promise, resolve, reject } = Promise.withResolvers();
    window.routes = promise;
    window.eval(read("thread_documents.js"));
  window.eval(read("thread_media.js").replace('import("./generated/v1-routes.js")', "window.routes"));
    window.fwThreadMedia.append(root, "output/start.png", "Before");
    assert.equal(root.querySelector("img").src, "/v1/media/local?path=output%2Fstart.png");
    const slot = window.document.createElement("div");
    const pending = window.fwThreadMedia.t3Attachments(slot, [{ type: "image", id: "a", url: "https://invalid.example/ignored" }]);
    const early = slot.querySelector("img")?.getAttribute("src");
    if (offline) reject(new Error("offline"));
    else resolve({ V1_ROUTES: { getMediaLocal: "/generated/local", getIntegrationsT3AttachmentsId: "/generated/t3/{id}" },
      v1Route: (_, id) => "/generated/t3/" + id });
    assert.equal(await pending, 1);
    assert.equal(early, "/v1/integrations/t3/attachments/a");
    await settle();
    assert.equal(await window.fwThreadMedia.t3Attachments(slot, [{ type: "image", id: "b" }, { type: "image", id: "a/b" }]), 1);
    assert.equal(slot.querySelectorAll("img")[1].src, (offline ? "/v1/integrations/t3/attachments/" : "/generated/t3/") + "b");
    window.fwThreadMedia.appendMetadataUploads(root, { metadata: { upload_ids: ["att-one.png"] } });
    const path = offline ? "/v1/media/local" : "/generated/local";
    assert.equal(root.querySelectorAll("img")[1].src, path + "?path=%2Fv1%2Fuploads%2Fatt-one.png");
    if (!offline) {
      assert.equal(window.fwThreadMedia.append(root, "/generated/t3/pic_1", "View"), true);
      assert.equal(root.querySelectorAll("img")[2].src, "/generated/t3/pic_1");
      assert.equal(window.fwThreadMedia.isT3Attachment("/generated/t3/bad?extra"), false);
    }
  });
}

test("indexed T3 images recover independently on an unchanged row, with a finite retry budget", async t => {
  const { root, media, window, calls, timers, tick, created, revoked, fire } =
    fixture(t, [404, ok(), new Error("offline"), 503, ok()]);
  window.eval(read("thread_transcript.js"));
  const stream = window.document.body;
  root.dataset.replyId = "row";
  root.dataset.replyThread = "t3:1";
  const rows = window.fwThreadTranscript.reconcile(stream, "t3:1");
  rows.add(root, "same");
  rows.finish();
  window.routes = await import("data:text/javascript;base64," +
    Buffer.from(read("generated/v1-routes.js")).toString("base64"));
  await media.t3Attachments(root, [
    { type: "image", id: "front", url: "https://invalid.example/ignored", name: "Front" },
    { type: "image", id: "back" },
  ]);
  await settle();
  const retry = root.querySelector(".fw-media-retry");
  const back = root.querySelector("img");
  fire(back, "load");
  assert.equal(root.dataset.mediaFailed, undefined);
  assert.match(retry.getAttribute("aria-label"), /Retry Front/);
  const next = window.fwThreadTranscript.reconcile(stream, "t3:1");
  assert.equal(next.retain({ message_id: "row" }, "same"), true);
  next.finish();
  await tick(1000);
  await tick(4000);
  assert.equal(timers.size, 0);
  assert.equal(calls.length, 4);
  retry.click();
  retry.click();
  await settle();
  assert.deepEqual(calls, ["front", "back", "front", "front", "front"]
    .map(id => ["/v1/integrations/t3/attachments/" + id, "no-store"]));
  assert.equal(root.querySelectorAll("img")[1], back);
  assert.equal(root.querySelector(".fw-media-retry"), null);
  assert.equal(retry.querySelector("img").src, "blob:test-1");
  fire(retry.querySelector("img"), "load");
  assert.deepEqual(revoked, []);
  root.replaceChildren();
  await settle();
  assert.deepEqual(revoked.sort(), created.sort());
  assert.equal(timers.size, 0);
});

test("a manual retry cancels backoff and permanent failures wait for the user", async t => {
  const { root, media, calls, timers, created, revoked, fire } =
    fixture(t, [429, 403, { ...ok(), headers: { get: () => "text/html" } }, ok()], false);
  media.append(root, "/v1/uploads/att-generated.png", "Generated");
  const image = root.querySelector("img");
  const route = "/v1/media/local?path=%2Fv1%2Fuploads%2Fatt-generated.png";
  assert.equal(image.src, route);
  fire(image, "error");
  fire(image, "error");
  await settle();
  assert.equal(timers.size, 1);
  const retry = root.querySelector(".fw-media-retry");
  for (let attempt = 2; attempt <= 4; attempt++) {
    retry.click();
    await settle();
    assert.equal(calls.length, attempt);
    assert.equal(timers.size, 0);
  }
  assert.equal(root.querySelector("img"), image);
  assert.deepEqual(calls, Array(4).fill([route, "no-store"]));
  assert.equal(created.length, 1);
  fire(image, "load");
  assert.deepEqual(revoked, []);
  root.replaceChildren();
  await settle();
  assert.deepEqual(revoked, created);
});

test("optimistic upload Markdown is portable and idempotent", t => {
  const { media } = fixture(t, []);
  const items = [{ upload_id: "att-A.jpg" }, { upload_id: "att-A.jpg" }, { upload_id: "att-B.png" }];
  const once = media.withUploads("Look", items);
  assert.equal(once, "Look\n\n![Attached image](/v1/uploads/att-A.jpg)\n\n![Attached image](/v1/uploads/att-B.png)");
  assert.equal(media.withUploads(once, items), once);
});

test("private uploads deduplicate by ID even while the rendered image uses a blob URL", async t => {
  const { root, media, calls, window } = fixture(t, [ok(), ok(), { ok: true, blob: async () => ({ type: "image/webp" }) }]);
  const ids = ["att-old.png", "att-new.webp", "att-new.webp", "../att-bad.png",
    "att-a.svg", "att-evil%2Ffile.png", null, ["att-array.png"]];
  media.append(root, "/api/uploads/att-old.png", "Old photo");
  await settle();
  assert.equal(root.querySelector("img").src, "blob:test-0");
  const message = { metadata: { upload_ids: ids } };
  media.appendMetadataUploads(root, message);
  media.appendMetadataUploads(root, message);
  media.appendMetadataUploads(root, { metadata: { upload_ids: "att-string.png" } });
  await settle();
  const route = "/v1/media/local?path=%2Fv1%2Fuploads%2F";
  assert.deepEqual(calls, [[route + "att-old.png", "no-store"], [route + "att-new.webp", "no-store"]]);
  const downloads = root.querySelectorAll(".fw-media-download");
  assert.equal(downloads.length, 2);
  let filename;
  window.HTMLAnchorElement.prototype.click = function () { filename = this.download; };
  downloads[1].click();
  await settle();
  assert.deepEqual(calls[2], [route + "att-new.webp", "no-store"]);
  assert.equal(filename, "att-new.webp");
});

test("removal during backoff, fetch or decode stops work and releases every blob once", async t => {
  const { promise, resolve } = Promise.withResolvers();
  const { root, media, calls, timers, tick, created, revoked, fire } =
    fixture(t, [ok(), promise, ok()]);
  const append = () => media.append(root, "C:/state/media/output.png", "Output");
  append();
  await settle();
  const first = root.querySelector("img");
  fire(first, "error");
  fire(first, "error");
  root.replaceChildren();
  await tick(1000);
  assert.equal(calls.length, 1);
  append();
  root.replaceChildren();
  resolve(ok());
  await settle();
  assert.equal(created.length, 1);
  append();
  await settle();
  const last = root.querySelector("img");
  root.replaceChildren();
  await settle();
  assert.equal(created.length, 2);
  assert.deepEqual(revoked, created);
  fire(last, "error");
  assert.deepEqual(revoked, created);
  assert.equal(timers.size, 0);
  assert.equal(calls.length, 3);
});

test("rows mounted after rendering can recover from a decode error during zoom", async t => {
  const { window, root, media, tick, created, revoked, fire } = fixture(t, [ok(), ok()]);
  window.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  window.HTMLDialogElement.prototype.close = function () {
    this.open = false;
    this.dispatchEvent(new window.Event("close"));
  };
  const row = window.document.createElement("p");
  media.append(row, "output/result.png", "Result");
  root.append(row);
  await settle();
  const thumb = row.querySelector("button");
  thumb.click();
  fire(window.document.querySelector("dialog img"), "error");
  assert.equal(window.document.querySelector("dialog"), null);
  assert.match(thumb.textContent, /Retry/);
  await tick(1000);
  const result = thumb.querySelector("img");
  fire(result, "load");
  assert.deepEqual(revoked, [created[0]]);
  thumb.click();
  assert.equal(window.document.querySelector("dialog img"), result);
  root.replaceChildren();
  await settle();
  assert.deepEqual(revoked, created);
});

test("Main snapshot keeps a pending fetch and decode, then resumes expired backoff only once", async t => {
  const pending = Promise.withResolvers();
  const { window, root, media, signals, calls, created, revoked, tick, fire } =
    fixture(t, [pending.promise, ok(), 404, ok()]);
  const stream = window.document.body;
  for (const name of ["fetch", "decode", "retry"]) media.append(root, "output/" + name + ".png", name);
  await settle();
  const [fetching, decoding] = root.querySelectorAll("img");
  window.__fwSavedMainConsoleHtml = [root];
  stream.replaceChildren("Another thread");
  await settle();
  assert.equal(signals[0].aborted, false);
  assert.deepEqual(revoked, []);
  pending.resolve(ok());
  await tick(1000);
  assert.equal(calls.length, 3);
  assert.equal(fetching.src, "blob:test-1");
  fire(decoding, "load");
  assert.deepEqual(revoked, []);
  stream.replaceChildren(...window.__fwSavedMainConsoleHtml);
  await settle();
  assert.equal(calls.length, 4);
  assert.equal(root.querySelector(".fw-media-retry"), null);
  assert.deepEqual([...root.querySelectorAll("img")].slice(0, 2), [fetching, decoding]);
  fire(fetching, "load");
  fire(root.querySelector('img[alt="retry"]'), "load");
  assert.deepEqual(revoked, []);
  window.__fwSavedMainConsoleHtml = "";
  stream.replaceChildren();
  await settle();
  assert.deepEqual(revoked.sort(), created.sort());
});

test("last reader aborts in-flight work, remount ignores stale bytes and restarts without retry", async t => {
  const old = Promise.withResolvers();
  const { window, root, media, calls, signals, created, revoked, fire } = fixture(t, [old.promise, ok()]);
  media.append(root, "file:///C:/shots/side%20view.png", "file");
  media.append(root, "C:\\shots\\side view.png", "path");
  const [first, second] = root.querySelectorAll(".fw-media-thumb");
  first.remove();
  await settle();
  assert.equal(calls.length, 1);
  assert.equal(signals[0].aborted, false);
  root.remove();
  await settle();
  assert.equal(signals[0].aborted, true);
  window.document.body.append(root);
  await settle();
  assert.equal(calls.length, 2);
  old.resolve(ok());
  await settle();
  assert.equal(created.length, 1);
  assert.equal(second.querySelector("img").src, created[0]);
  fire(second.querySelector("img"), "load");
  assert.deepEqual(revoked, []);
  root.remove();
  await settle();
  assert.deepEqual(revoked, created);
});

test("51 distinct visible images and a queued alias use three slots through response body reads", async t => {
  const bodies = Array.from({ length: 51 }, () => Promise.withResolvers());
  const { root, media, calls, created, revoked, fire } =
    fixture(t, bodies.map(body => ({ ...ok(), blob: () => body.promise })));
  for (let i = 0; i < bodies.length; i++) media.append(root, "output/" + i + ".png", String(i));
  media.append(root, "./output/50.png", "duplicate");
  await settle();
  for (let i = 0; i < bodies.length; i++) {
    assert.equal(calls.length, Math.min(3 + i, bodies.length));
    bodies[i].resolve("bytes");
    await settle();
  }
  assert.equal(calls.length, 51);
  assert.equal(new Set(calls.map(([url]) => url)).size, 51);
  assert.equal(created.length, 52);
  for (const img of root.querySelectorAll("img")) fire(img, "load");
  assert.deepEqual(revoked, []);
  root.replaceChildren();
  await settle();
  assert.deepEqual(revoked.sort(), created.sort());
});

test("viewport admission ignores offscreen, discarded and scrolled-away queued thumbnails", async t => {
  let notify;
  const observed = new Set();
  class Viewport {
    constructor(callback) { notify = (target, isIntersecting) => callback([{ target, isIntersecting }]); }
    observe(target) { observed.add(target); }
    unobserve(target) { observed.delete(target); }
  }
  const wait = Promise.withResolvers();
  const { root, media, calls } = fixture(t, [wait.promise, wait.promise, wait.promise, ok()], true, Viewport);
  for (let i = 0; i < 6; i++) media.append(root, "output/" + i + ".png", String(i));
  const thumbs = [...observed];
  assert.equal(thumbs.length, 6);
  assert.equal(calls.length, 0);
  for (const thumb of thumbs.slice(0, 5)) notify(thumb, true);
  assert.equal(calls.length, 3);
  thumbs[3].remove();
  notify(thumbs[4], false);
  await settle();
  wait.resolve(ok());
  await settle();
  assert.equal(calls.length, 3);
  notify(thumbs[4], true);
  await settle();
  assert.equal(calls.length, 4);
  assert.match(calls[3][0], /4\.png$/);
  assert.deepEqual([...observed], [thumbs[5]]);
});

test("Markdown, local media URLs, upload aliases and metadata share reads only within one scope", async t => {
  const { window, root, calls, media, created, revoked, fire } = fixture(t, [ok(), ok(), ok()]);
  const html = require("./support/web_page.cjs").dashboardPage();
  const section = (a, b) => html.slice(html.indexOf(a), html.indexOf(b, html.indexOf(a)));
  window.eval(section("function isSafeMediaUrl(", "function isValidThreadLinkId(") +
    section("function appendInlineRich(", "// 1. Compact Auto pill"));
  window.fwRenderRichText(root, [
    "![first](uploads/att-one.png)", "![second](/api/uploads/att-one.png)",
    "![third](/v1/media/local?path=%2Fv1%2Fuploads%2Fatt-one.png)",
    "![fourth](file:///C:/shots/a%20b.png)", "![last](C:/shots/a%20b.png)",
  ].join("\n"));
  media.appendMetadataUploads(root, { metadata: { upload_ids: ["att-one.png"] } });
  const other = window.document.createElement("article");
  window.document.body.append(other);
  media.append(other, "/v1/uploads/att-one.png", "other");
  await settle();
  assert.equal(calls.length, 3);
  assert.equal(created.length, 6);
  assert.equal(root.querySelectorAll(".fw-media-download").length, 5);
  for (const img of window.document.querySelectorAll("img")) fire(img, "load");
  assert.deepEqual(revoked, []);
  root.replaceChildren();
  other.remove();
  await settle();
  assert.deepEqual(revoked.sort(), created.sort());
  for (const path of ["..%2Fsecret.png", "https%3A%2F%2Fexample.invalid%2Fa.png", "a.png&path=b.png"]) {
    assert.equal(media.append(root, "/v1/media/local?path=" + path, "bad"), false);
  }
});

test("rich text accepts canonical T3 images and raw Windows percent names, keeping URLs strict", async t => {
  const { window, root, calls, media, created, revoked, fire } = fixture(t, [ok(), ok(), ok()]);
  window.routes = await import("data:text/javascript;base64," +
    Buffer.from(read("generated/v1-routes.js")).toString("base64"));
  const url = window.routes.v1Route("getIntegrationsT3AttachmentsId", "pic_1");
  const html = require("./support/web_page.cjs").dashboardPage();
  const section = (a, b) => html.slice(html.indexOf(a), html.indexOf(b, html.indexOf(a)));
  window.eval(section("function isSafeMediaUrl(", "function isValidThreadLinkId(") +
    section("function appendInlineRich(", "// 1. Compact Auto pill"));
  window.fwRenderRichText(root, [
    "![view](" + url + ")", "See `C:\\shots\\100% done.png` here", "`C:/shots/100% done.png`",
    "![encoded](C:/shots/100%25%20done.png)", "`C:\\shots\\A&B.png`",
    "![bad](file:///C:/shots/100% done.png)", "![bad](C:/shots/100% done.png)",
    "`workspace://shots/100% done.png`", "`file:///C:/shots/bad%xx.png`",
    "`C:\\shots\\%2e%2e\\100% done.png`",
  ].join("\n"));
  await media.t3Attachments(root, [{ type: "image", id: "pic_1" }]);
  await settle();
  assert.deepEqual(calls.map(([path]) => path), [url, media.localMediaUrl("C:/shots/100% done.png"),
    media.localMediaUrl("C:/shots/A&B.png")]);
  assert.equal(root.querySelector("img").alt, "view");
  assert.equal(created.length, 5);
  for (const image of root.querySelectorAll("img")) fire(image, "load");
  assert.deepEqual(revoked, []);
  root.replaceChildren();
  await settle();
  assert.deepEqual(revoked.sort(), created.sort());
  for (const path of [url + "?a", url + "#a", url + "/a", url + "%2Fb", url + ".png",
    url.replace("pic_1", "_pic"), url + "a".repeat(252), "https://example.invalid" + url,
    media.localMediaUrl("C:/shots/bad.png").replace("bad", "%zz")]) {
    assert.equal(media.append(root, path, "invalid"), false, path);
  }
});

test("bearer replacement separates identical private requests and discards old bytes", async t => {
  const old = Promise.withResolvers(), current = Promise.withResolvers();
  const { window, root, media, calls, created } = fixture(t, [old.promise, current.promise]);
  window.fwPrivateFetch.mediaAuthEpoch = 1;
  media.append(root, "output/result.png", "old");
  window.fwPrivateFetch.mediaAuthEpoch++;
  media.append(root, "output/result.png", "new");
  assert.equal(calls.length, 2);
  old.resolve(ok());
  await settle();
  assert.equal(created.length, 0);
  current.resolve(ok());
  await settle();
  assert.equal(calls.length, 2);
  assert.equal(created.length, 2);
});

test("direct same-origin loads are bounded too and release their slot after unmount", async t => {
  const { root, media, calls, fire } = fixture(t, [], false);
  for (let i = 0; i < 6; i++) media.append(root, "output/" + i + ".png", String(i));
  const images = [...root.querySelectorAll("img")];
  assert.equal(root.querySelectorAll("img[src]").length, 3);
  images[0].parentNode.remove();
  await settle();
  assert.equal(images[0].hasAttribute("src"), false);
  assert.match(images[3].src, /3\.png$/);
  fire(images[1], "load");
  fire(images[2], "load");
  assert.match(images[5].src, /5\.png$/);
  assert.equal(calls.length, 0);
});

test("New Chat discards a detached snapshot and releases its pending fetch, decode and retry", async t => {
  const pending = Promise.withResolvers();
  const { window, root, media, signals, created, revoked, timers } = fixture(t, [pending.promise, ok(), 404]);
  for (const name of ["fetch", "decode", "retry"]) media.append(root, "output/" + name + ".png", name);
  await settle();
  window.__fwSavedMainConsoleHtml = [root];
  root.remove();
  await settle();
  assert.equal(signals[0].aborted, false);
  assert.equal(timers.size, 1);
  window.__fwSavedMainConsoleHtml = "";
  window.document.body.replaceChildren("New Chat");
  await settle();
  assert.equal(signals[0].aborted, true);
  assert.equal(timers.size, 0);
  assert.equal(created.length, 1);
  assert.deepEqual(revoked, created);
  pending.resolve(ok());
  await settle();
  assert.equal(created.length, 1);
});

test("automatic retries wait for visibility again, manual retry skips the viewport wait", async t => {
  let notify;
  class Viewport {
    constructor(callback) { notify = target => callback([{ target, isIntersecting: true }]); }
    observe() {}
    unobserve() {}
  }
  const { root, media, calls, tick, timers } = fixture(t, [404, 429, ok()], true, Viewport);
  media.append(root, "output/retry.png", "retry");
  const button = root.querySelector("button");
  notify(button);
  await settle();
  await tick(1000);
  assert.equal(calls.length, 1);
  notify(button);
  await settle();
  assert.equal(calls.length, 2);
  button.click();
  await settle();
  assert.equal(timers.size, 0);
  assert.equal(calls.length, 3);
  assert.equal(button.querySelector("img").src, "blob:test-0");
});

test("drive aliases share one request while workspace names and filename case stay distinct", async t => {
  const { root, media, calls, created } = fixture(t, [ok(), ok(), ok(), ok()]);
  const paths = ["file:///c:/out/view%20A.png", "C:\\out\\view A.png", "C:/out/view a.png",
    "workspace://art/out/view.png", "workspace://docs/out/view.png"];
  for (const path of paths) media.append(root, path, "preview");
  await settle();
  assert.deepEqual(calls.map(([url]) => url), [
    "C:/out/view A.png", "C:/out/view a.png", "workspace://art/out/view.png", "workspace://docs/out/view.png",
  ].map(media.localMediaUrl));
  assert.equal(created.length, 5);
});

test("a delayed mount can start a queued image after Main returns without new markup", async t => {
  const pending = Promise.withResolvers();
  const { root, media, window, calls } = fixture(t, [pending.promise, pending.promise, pending.promise, ok()]);
  const body = window.document.body;
  root.remove();
  for (let i = 0; i < 4; i++) media.append(root, "output/" + i + ".png", "pending");
  await settle();
  assert.equal(calls.length, 0);
  body.append(root);
  await settle();
  assert.equal(calls.length, 3);
  window.__fwSavedMainConsoleHtml = [root];
  root.remove();
  await settle();
  pending.resolve(ok());
  await settle();
  assert.equal(calls.length, 3);
  body.append(root);
  await settle();
  assert.equal(calls.length, 4);
  assert.equal(root.querySelectorAll("img[src]").length, 4);
});

test("blob URL survives reparenting and revokes only on permanent unmount or replacement", async t => {
  const { window, root, media, calls, created, revoked, fire } = fixture(t, [ok()]);
  media.append(root, "output/reparent.png", "Reparent");
  await settle();
  const thumb = root.querySelector(".fw-media-thumb");
  const img = thumb.querySelector("img");
  fire(img, "load");
  assert.deepEqual(revoked, []);
  // Synchronous reparent (e.g. reconcile().finish() insertBefore) keeps blob and src intact.
  const other = window.document.createElement("section");
  window.document.body.append(other);
  other.append(root);
  await settle();
  assert.deepEqual(revoked, []);
  assert.equal(img.src, created[0]);
  assert.equal(calls.length, 1);
  // Retaining in Main Console snapshot while detached keeps blob alive.
  window.__fwSavedMainConsoleHtml = [root];
  root.remove();
  await settle();
  assert.deepEqual(revoked, []);
  assert.equal(img.src, created[0]);
  // Permanent unmount revokes the blob once.
  window.__fwSavedMainConsoleHtml = "";
  window.document.body.append(window.document.createElement("div"));
  await settle();
  assert.deepEqual(revoked, created);
});

test("ready image re-decode error triggers bounded loadPrivate retries and shows Retry after cap", async t => {
  const { root, media, calls, created, revoked, fire } = fixture(t, [ok(), ok(), ok()]);
  media.append(root, "output/redecode.png", "Redecode");
  await settle();
  const img = root.querySelector("img");
  fire(img, "load");
  assert.equal(created.length, 1);
  assert.deepEqual(revoked, []);
  // First ready re-decode failure revokes stale blob and fetches fresh bytes.
  fire(img, "error");
  await settle();
  assert.equal(calls.length, 2);
  assert.deepEqual(revoked, [created[0]]);
  assert.equal(img.src, created[1]);
  fire(img, "load");
  // Second ready re-decode failure triggers 2nd bounded retry.
  fire(img, "error");
  await settle();
  assert.equal(calls.length, 3);
  assert.deepEqual(revoked, [created[0], created[1]]);
  fire(img, "load");
  // Third ready re-decode failure exhausts cap and surfaces explicit Retry button.
  fire(img, "error");
  await settle();
  assert.equal(calls.length, 3);
  assert.ok(root.querySelector(".fw-media-retry"));
});

test("401 triggers one auth refresh check and retries once before failing", async t => {
  const { window, root, media, calls, created, fire } = fixture(t, [401, ok(), 401, 401]);
  let authChecks = 0;
  window.__fwCheckAuthGate = async () => { authChecks++; };
  media.append(root, "output/auth-ok.png", "AuthOK");
  await settle();
  assert.equal(authChecks, 1);
  assert.equal(calls.length, 2);
  assert.equal(created.length, 1);
  fire(root.querySelector("img"), "load");
  // Persistent 401 fails after single refresh retry without looping.
  media.append(root, "output/auth-fail.png", "AuthFail");
  await settle();
  assert.equal(authChecks, 2);
  assert.equal(calls.length, 4);
  assert.ok(root.querySelector(".fw-media-retry"));
});

test("403 retries on Android WebView UA and on online reconnect with bounded backoff", async t => {
  const { window, root, media, calls, tick, timers } = fixture(t, [403, ok()]);
  Object.defineProperty(window.navigator, "userAgent", {
    configurable: true, value: "Mozilla/5.0 OrbisNativeFailover",
  });
  media.append(root, "output/android-vpn.png", "AndroidVPN");
  await settle();
  assert.equal(calls.length, 1);
  assert.equal(timers.size, 1);
  await tick(1000);
  assert.equal(calls.length, 2);
  assert.equal(root.querySelector(".fw-media-retry"), null);

  // Desktop 403 waits until online reconnect, then runs bounded backoff retry.
  const desktop = fixture(t, [403, ok()]);
  desktop.media.append(desktop.root, "output/desktop-403.png", "Desktop403");
  await settle();
  assert.equal(desktop.calls.length, 1);
  assert.equal(desktop.timers.size, 0);
  desktop.window.dispatchEvent(new desktop.window.Event("online"));
  assert.equal(desktop.timers.size, 1);
  await desktop.tick(1000);
  assert.equal(desktop.calls.length, 2);
  assert.equal(desktop.root.querySelector(".fw-media-retry"), null);
});

test("unavailable sets row.dataset.mediaFailed on .orch-entry and clears once all thumbnails are ready", async t => {
  const { window, media, tick, fire } = fixture(t, [404, ok(), ok()]);
  window.eval(read("thread_transcript.js"));
  const stream = window.document.body;
  const row = window.document.createElement("article");
  row.className = "orch-entry";
  row.dataset.replyId = "r1";
  row.dataset.replyThread = "chat";
  const rows = window.fwThreadTranscript.reconcile(stream, "chat");
  rows.add(row, "v1");
  rows.finish();
  media.append(row, "output/a.png", "A");
  media.append(row, "output/b.png", "B");
  await settle();
  assert.equal(row.dataset.mediaFailed, "1");
  const next = window.fwThreadTranscript.reconcile(stream, "chat");
  assert.equal(next.retain({ id: "r1" }, "v1"), false);
  // Second image loading alone does not clear mediaFailed while first is failed.
  const secondImg = row.querySelectorAll(".fw-media-thumb img")[0];
  fire(secondImg, "load");
  assert.equal(row.dataset.mediaFailed, "1");
  // Once first image retries and loads, mediaFailed clears.
  await tick(1000);
  fire(row.querySelectorAll(".fw-media-thumb img")[0], "load");
  assert.equal(row.dataset.mediaFailed, undefined);
});

test("T3 image_refs and attachments deduplicate via data-fw-t3-id", async t => {
  const { root, media, calls } = fixture(t, [ok(), ok()]);
  const t3Url = "/v1/integrations/t3/attachments/pic_dedup";
  assert.equal(media.append(root, t3Url, "From ref"), true);
  assert.equal(media.append(root, t3Url, "Duplicate ref"), true);
  const added = await media.t3Attachments(root, [
    { type: "image", id: "pic_dedup", name: "Dup" },
    { type: "image", id: "pic_dedup", name: "Dup2" },
    { type: "image", id: "pic_second", name: "Second" },
  ]);
  await settle();
  assert.equal(added, 1);
  const buttons = [...root.querySelectorAll("[data-fw-t3-id]")];
  assert.deepEqual(buttons.map(b => b.dataset.fwT3Id), ["pic_dedup", "pic_second"]);
  assert.equal(calls.length, 2);
});

test("blob eviction skips zoomed image in open dialog and parked evicted thumbnail remounts cleanly", async t => {
  const { window, root, media, created, revoked, fire } =
    fixture(t, Array.from({ length: 130 }, () => ok()));
  window.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  window.HTMLDialogElement.prototype.close = function () {
    this.open = false;
    this.dispatchEvent(new window.Event("close"));
  };

  // Mount oldest blob and zoom it in an open <dialog>.
  media.append(root, "output/0.png", "Zoomed");
  await settle();
  const zoomedBtn = root.querySelector(".fw-media-thumb");
  const zoomedImg = zoomedBtn.querySelector("img");
  fire(zoomedImg, "load");
  zoomedBtn.click();
  const dialog = window.document.querySelector("dialog[open]");
  assert.ok(dialog);
  assert.equal(dialog.querySelector("img"), zoomedImg);
  assert.equal(zoomedImg.src, created[0]);

  // Mount second-oldest blob in a separate row, then park it in Main Console snapshot.
  const parkedRow = window.document.createElement("article");
  window.document.body.append(parkedRow);
  media.append(parkedRow, "output/1.png", "Parked");
  await settle();
  const parkedImg = parkedRow.querySelector("img");
  fire(parkedImg, "load");
  window.__fwSavedMainConsoleHtml = [parkedRow];
  parkedRow.remove();
  await settle();
  assert.deepEqual(revoked, []);

  // Mount 127 more blobs (total 129) so MAX_LIVE_BLOBS (128) triggers eviction.
  for (let i = 2; i <= 128; i++) {
    media.append(root, "output/" + i + ".png", String(i));
    await settle();
    const imgs = root.querySelectorAll(".fw-media-thumb img");
    fire(imgs[imgs.length - 1], "load");
  }

  // Zoomed dialog keeps its <img> and blob src; parked non-zoomed blob is evicted instead.
  assert.equal(dialog.open, true);
  assert.equal(dialog.querySelector("img"), zoomedImg);
  assert.equal(zoomedImg.src, created[0]);
  assert.ok(!revoked.includes(created[0]));
  assert.deepEqual(revoked, [created[1]]);
  assert.equal(parkedImg.hasAttribute("src"), false);

  // Re-mounting the parked row fetches a fresh blob URL cleanly while zoomed dialog stays intact.
  window.document.body.append(parkedRow);
  await settle();
  assert.equal(parkedImg.src, created[129]);
  assert.equal(dialog.querySelector("img"), zoomedImg);
  assert.equal(zoomedImg.src, created[0]);
  dialog.close();
  window.__fwSavedMainConsoleHtml = "";
});

test("fw-local-image connectedCallback deduplicates T3 attachment inside nested Markdown", async t => {
  const { window, root, media, calls } = fixture(t, [ok()]);
  const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");
  const start = html.indexOf('if (window.customElements && !window.customElements.get("fw-local-image"))');
  const end = html.indexOf("function renderInline(", start);
  window.eval(html.slice(start, end));

  const md = window.document.createElement("div");
  md.className = "fw-md";
  root.append(md);
  const t3Url = "/v1/integrations/t3/attachments/pic_nested";
  await media.t3Attachments(md, [{ type: "image", id: "pic_nested", name: "Nested" }]);
  await settle();

  const ul = window.document.createElement("ul");
  const li = window.document.createElement("li");
  const el = window.document.createElement("fw-local-image");
  el.dataset.path = t3Url;
  el.textContent = "Duplicate in list";
  li.append(el);
  ul.append(li);
  md.append(ul);
  await settle();

  assert.equal(md.querySelectorAll('[data-fw-t3-id="pic_nested"]').length, 1);
  assert.equal(el.querySelector(".fw-media-thumb"), null);
  assert.equal(calls.length, 1);
});

test("fwPrivateFetch allows /v1/attachments and T3 draft surfaces retryable errors on 401 and 5xx", async () => {
  const vm = require("node:vm");
  const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");
  const section = (a, b) => html.slice(html.indexOf(a), html.indexOf(b, html.indexOf(a)));
  const { V1_ROUTES } = await import("../web/assets/generated/v1-routes.js");
  const calls = [];
  const win = {};
  vm.runInNewContext(section("window.fwPrivateFetch =", "window.sendProjectPrompt ="), {
    window: win, URL, Headers, location: { origin: "https://app.example" },
    harnessBearer: true, harnessHeaders: () => ({ Authorization: "Bearer tok" }),
    fetch: (path, options) => { calls.push({ path, options }); return Promise.resolve({ ok: true }); }
  });
  await win.fwPrivateFetch(V1_ROUTES.postAttachments, { method: "POST" });
  assert.equal(calls[0].path, "/v1/attachments");
  assert.equal(calls[0].options.headers.get("Authorization"), "Bearer tok");

  for (const status of [401, 500, 503]) {
    const toasts = [];
    let authChecked = 0;
    const ctx = vm.createContext({
      window: {
        V1_ROUTES,
        __fwSyncComposerButtons() {},
        __fwCurrentT3: () => ({ id: "t3:chat" }),
        __fwCheckAuthGate: () => { authChecked++; },
        fwPrivateFetch: async url => {
          assert.equal(url, "/v1/attachments");
          return { ok: false, status };
        },
      },
      state: { attachments: [], attachmentUploads: 0 },
      isTextLikeFile: () => false,
      renderAttachments() {},
      showToast: msg => toasts.push(msg),
      URL: { createObjectURL: f => "blob:" + f.name, revokeObjectURL() {} },
      FileReader: class { readAsDataURL() { this.result = "data:image/png;base64,iVBORw0KGgo="; this.onload(); } },
    });
    vm.runInContext(section("    async function ingestAttachedFiles(", "    // Composer Ask Clarifying Questions"), ctx);
    const added = await ctx.window.fwAttachFiles([{ name: "shot.png", size: 8, type: "image/png" }]);
    assert.equal(added, 0, "status " + status);
    assert.equal(ctx.state.attachments.length, 0);
    assert.match(toasts.at(-1), /retry/i);
    if (status === 401) assert.equal(authChecked, 1);
  }
});
