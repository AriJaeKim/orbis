const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { createRequire } = require("node:module");
const { JSDOM } = createRequire(require.resolve("../desktop/package.json"))("jsdom");
const read = name => readFileSync(require.resolve("../web/" + name), "utf8");
const html = require("./support/web_page.cjs").dashboardPage();
function section(start, end, offset = 0) {
  const a = html.indexOf(start, offset);
  const b = html.indexOf(end, a);
  assert.ok(a >= 0 && b > a, start);
  return html.slice(a, b);
}
function page(t, body = "") {
  const { window } = new JSDOM(body, { url: "https://localhost/", runScripts: "outside-only" });
  t.after(() => window.close());
  return window;
}
function loops(t, item, schedules = {}) {
  const window = page(t, section('<dialog', '</dialog>', html.lastIndexOf("<dialog", html.indexOf('id="fwLoopEditDialog"'))) + "</dialog>");
  const calls = [];
  const replies = [];
  window.fetch = async (path, { method, body }) => {
    calls.push([method, path, body && JSON.parse(body)]);
    const [status, data] = await replies.shift();
    return new Response(JSON.stringify(data), { status });
  };
  const key = "fw_loop_overrides_v1";
  window.localStorage.setItem(key, JSON.stringify({ custom: item ? { [item.id]: item } : {} }));
  window.schedules = schedules;
  window.eval(read("assets/schedule-run.js"));
  window.confirm = () => true;
  window.waveACustomProviders = [];
  window.eval("const fwRetryRead = fn => fn();\n" +
    section("function toast(msg)", "  // WAVE A: Universal", html.indexOf('id="fwWaveABCLogoScript"')) +
    section("const LOOP_OVERRIDES_STORAGE_KEY", "if (loopsRefreshBtn) loopsRefreshBtn.addEventListener") +
    "nativeSchedulesById = schedules; window.editor = { openLoopEditor, findLoopById, runLoopNowFromEditor, saveLoopFromEditor, deleteOrResetLoopFromEditor };");
  const editor = window.editor;
  editor.openLoopEditor(editor.findLoopById(item?.id ?? Object.keys(schedules)[0]));
  return { calls, replies, editor, window, doc: window.document, saved: () => JSON.parse(window.localStorage.getItem(key)).custom };
}
const custom = { id: "custom-report", name: "Report", prompt: "Collect status", schedule_id: "sched-abc", enabled: false };

test("active custom schedule reopens active and Run Now only queues its existing ID", async t => {
  const { calls, replies, editor, doc } = loops(t, custom, { "sched-abc": { id: "sched-abc", status: "active" } });
  assert.equal(doc.querySelector("#fwLoopEditStatusToggle").getAttribute("aria-checked"), "true");
  replies.push([202, { queued: true }]);
  await editor.runLoopNowFromEditor();
  assert.deepEqual(calls, [["POST", "/v1/schedules/sched-abc/run", {}]]);
});

for (const status of ["succeeded", "failed"]) {
  test("Run Now leaves retirement to the daemon after the run " + status, async t => {
    const { calls, replies, editor, saved, window } = loops(t, { ...custom, enabled: true, schedule_id: "" });
    let poll;
    const waiting = new Promise(resolve => {
      const setTimeout = window.setTimeout.bind(window);
      window.setTimeout = (callback, delay) => {
        if (delay !== 2_000) return setTimeout(callback, delay);
        poll = callback;
        resolve();
      };
    });
    const detail = status => [200, { schedule: { run_history: [{ status }] } }];
    replies.push(
      [201, { schedule: { id: "sched-once" } }],
      [202, { queued: true }],
      detail("pending"),
      [200, { schedule: { auto_retire: false, run_history: [{ status }] } }],
    );
    const run = editor.runLoopNowFromEditor();
    await Promise.race([waiting, run]);
    assert.equal(typeof poll, "function");
    assert.equal(calls.length, 3);
    poll();
    await run;
    assert.equal(calls[0][1], "/v1/schedules");
    assert.equal(calls[0][2].status, "paused");
    assert.equal(calls[0][2].max_iterations, 1);
    assert.equal(calls[0][2].auto_retire, true);
    assert.match(window.document.querySelector("#fwLoopEditStatusBanner").textContent, new RegExp(status));
    assert.deepEqual(calls.slice(1), [
      ["POST", "/v1/schedules/sched-once/run", {}],
      [undefined, "/v1/schedules/sched-once", undefined],
      [undefined, "/v1/schedules/sched-once", undefined],
    ]);
    assert.equal(saved()[custom.id].schedule_id, "");
    assert.equal(saved()[custom.id].enabled, true);
  });
}

test("Run Now leaves a rejected temporary record for daemon retirement", async t => {
  const { calls, replies, editor, doc } = loops(t, { ...custom, schedule_id: "" });
  replies.push(
    [201, { schedule: { id: "sched-once" } }],
    [429, { error: "queue full" }],
  );
  await editor.runLoopNowFromEditor();
  assert.equal(calls.length, 2);
  assert.match(doc.querySelector("#fwLoopEditStatusBanner").textContent, /Run Now failed/);
});

test("Delete Loop names the shared task and cancel leaves it untouched", async t => {
  const { calls, window, editor, saved } = loops(t, custom);
  let text;
  window.confirm = message => { text = message; return false; };
  await editor.deleteOrResetLoopFromEditor();
  assert.match(text, /Report/);
  assert.equal(calls.length, 0);
  assert.ok(saved()[custom.id]);
});

test("only a pending edit takes priority over daemon prompt and cadence", t => {
  for (const pending_sync of [false, true]) {
    const { editor } = loops(t, { ...custom, cadence: "daily", pending_sync }, {
      "sched-abc": { id: "sched-abc", prompt: "Current", cadence: { kind: "interval", interval_secs: 3600 } },
    });
    const loop = editor.findLoopById(custom.id);
    assert.equal(loop.prompt, pending_sync ? custom.prompt : "Current");
    assert.equal(loop.cadence, pending_sync ? "daily" : "hourly");
    if (!pending_sync) assert.equal(loop.enabled, null);
  }
});

test("saving an unrelated field omits the unchanged daemon prompt and cadence", async t => {
  const id = custom.schedule_id;
  const current = { id, name: "Report", prompt: "Current", status: "active",
    cadence: { kind: "interval", interval_secs: 3600 } };
  const { doc, replies, calls, editor } = loops(t, { ...custom, cadence: "daily" }, { [id]: current });
  doc.querySelector("#fwLoopEditName").value = "Renamed";
  replies.push([200, { schedule: { ...current, name: "Renamed", prompt: "Newer" } }]);
  await editor.saveLoopFromEditor();
  assert.equal(calls[0][0], "PATCH");
  assert.equal(calls[0][2].prompt, undefined);
  assert.equal(calls[0][2].cadence, undefined);
  assert.equal(editor.findLoopById(custom.id).prompt, "Newer");
});

test("Run Now on a saved task reports the backend cause after queue admission", async t => {
  const { doc, replies, editor } = loops(t, custom);
  replies.push([202, { queued: true, occurrence_id: "run" }],
    [200, { schedule: { run_history: [{ occurrence_id: "run", status: "failed", summary: "quota_exhausted" }] } }]);
  await editor.runLoopNowFromEditor();
  const banner = doc.querySelector("#fwLoopEditStatusBanner");
  assert.match(banner.textContent, /failed.*quota_exhausted/);
  assert.ok(banner.classList.contains("is-err"));
});

test("Delete Loop retains UI state until the daemon confirms that exact ID", async t => {
  const { calls, replies, editor, saved, doc } = loops(t, custom);
  for (const reply of [[403, { error: { code: "denied" } }], [200, { deleted: true, id: "sched-other" }]]) {
    replies.push(reply);
    await editor.deleteOrResetLoopFromEditor();
    assert.ok(saved()[custom.id]);
    assert.match(doc.querySelector("#fwLoopEditStatusBanner").textContent, /Delete failed/);
  }
  let finish;
  replies.push(new Promise(resolve => { finish = resolve; }));
  const pending = editor.deleteOrResetLoopFromEditor();
  assert.ok(saved()[custom.id]);
  assert.deepEqual(calls.at(-1), ["DELETE", "/v1/schedules/sched-abc", undefined]);
  finish([200, { deleted: true, id: "sched-abc" }]);
  await pending;
  assert.equal(saved()[custom.id], undefined);
  assert.equal(editor.findLoopById(custom.id), null);
});

test("Delete Loop works for a schedule loaded from the daemon without browser storage", async t => {
  const id = "sched-remote";
  const { calls, replies, editor, doc } = loops(t, null, {
    [id]: { id, name: "Remote", category: "custom", status: "paused" },
  });
  const button = doc.querySelector("#fwLoopEditDeleteBtn");
  assert.equal(button.hidden, false);
  assert.equal(button.textContent, "Delete Loop");
  replies.push([200, { deleted: true, id }]);
  await editor.deleteOrResetLoopFromEditor();
  assert.deepEqual(calls, [["DELETE", "/v1/schedules/sched-remote", undefined]]);
  assert.equal(editor.findLoopById(id), null);
});

test("Delete Loop warns if browser storage could not be updated", async t => {
  const { replies, editor, saved, window, doc } = loops(t, custom);
  window.Storage.prototype.setItem = () => { throw new Error("storage denied"); };
  replies.push([200, { deleted: true, id: custom.schedule_id }]);
  await editor.deleteOrResetLoopFromEditor();
  assert.ok(saved()[custom.id]);
  assert.match(doc.querySelector("#fwLoopEditStatusBanner").textContent, /could not remove its saved loop/);
});

test("Monitor sends a connected private bearer only to same-origin control routes", async t => {
  const window = page(t, "<section id='monitor'></section>");
  window.Headers = Headers;
  const calls = new Map();
  window.fetch = async (path, opts) => {
    calls.set(path, new Headers(opts.headers).get("Authorization"));
    assert.equal(opts.redirect, "error");
    return Response.json({});
  };
  window.eval(section('let harnessBearer = "";', "window.sendProjectPrompt =") + 'harnessBearer = "synthetic";');
  window.eval(read("assets/ops_panels.js"));
  const panels = window.fwOpsPanels.mount(window.document.querySelector("#monitor"));
  await panels.refreshAll();
  await panels.lookupReview("0123456789abcdef0123456789abcdef");
  await panels.createReview({ base_ref: "dev", head_sha: "abcd" });
  for (const path of ["/v1/harnesses", "/v1/reviews/0123456789abcdef0123456789abcdef", "/v1/reviews"]) {
    assert.equal(calls.get(path), "Bearer synthetic", path);
  }
  for (const path of ["/v1/prs", "/v1/wake/status", "/v1/wake/inbox", "/v1/experiments"]) {
    assert.equal(calls.get(path), null, path);
  }
  for (const [method, path] of [["POST", "/v1/wake/poll"], ["POST", "/v1/wake/delivery"], ["PUT", "/v1/experiments/settings"]]) {
    await window.fwPrivateFetch(path, { method });
    assert.equal(calls.get(path), "Bearer synthetic", path);
  }
  for (const path of ["/v1/capabilities", "/v1/prs", "/v1/prs/settings", "/v1/prs/watch",
    "/v1/prs/watch/pr_abc", "/v1/prs/pr_abc/ci-logs", "/v1/prs/pr_abc/ci-rerun",
    "/v1/projects/app/memory?q=test", "/v1/projects/app/memory/mem_123"]) {
    await window.fwPrivateFetch(path);
    assert.equal(calls.get(path), "Bearer synthetic", path);
  }
  for (const path of ["https://elsewhere.invalid/v1/prs/settings", "/v1/prs/unknown",
    "/v1/projects/app/memory/more/extra", "/v1/projects/app/rules"]) {
    assert.throws(() => window.fwPrivateFetch(path));
  }
  assert.throws(() => window.fwPrivateFetch("https://elsewhere.invalid/v1/harnesses"));
  assert.throws(() => window.fwPrivateFetch("https://elsewhere.invalid/v1/reviews"));
});

test("local Markdown images and links render safe, zoomable thumbnails with escaped paths", t => {
  const window = page(t, "<div></div>");
  const doc = window.document, root = doc.querySelector("div");
  window.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  window.HTMLDialogElement.prototype.close = function () { this.dispatchEvent(new window.Event("close")); };
  window.eval(read("assets/thread_documents.js"));
  window.eval(read("assets/thread_media.js"));
  window.eval(section("function isSafeMediaUrl(", "function isValidThreadLinkId(") +
    section("function appendInlineRich(", "window.fwRenderRichText =") + "window.inline = appendInlineRich;");
  window.inline(root, "A ![preview](C:/repo/a & b.png) [file](file:///C:/repo/foo%20bar.jpg) [local](/repo/demo.webp) Z");
  const images = [...root.querySelectorAll("img")];
  assert.deepEqual(images.map(img => img.getAttribute("src")), ["C:/repo/a & b.png", "C:/repo/foo bar.jpg", "/repo/demo.webp"]
    .map(path => "/v1/media/local?path=" + encodeURIComponent(path)));
  assert.equal(images[0].alt, "preview");
  root.querySelector("button").click();
  assert.equal(doc.querySelector("dialog[open] img"), images[0]);
  doc.querySelector("dialog button").click();
  assert.equal(doc.querySelector("dialog"), null);
  assert.equal(root.querySelector("img"), images[0]);
  root.replaceChildren();
  window.inline(root, "![x](file:///C:/repo/%2e%2e/image.png) ![x](C:/repo/doc.svg) [file](file:///tmp/a.txt) ![x](//host/share/a.jpg)");
  assert.equal(root.querySelector("img, a"), null);
});

test("chat rows render sent and generated images again on history reload", t => {
  const window = page(t, "<div></div>");
  const row = window.document.querySelector("div");
  window.eval(read("assets/thread_documents.js"));
  window.eval(read("assets/thread_media.js"));
  window.eval(section("function isSafeMediaUrl(", "function isValidThreadLinkId(") +
    section("function appendInlineRich(", "// 1. Compact Auto pill:"));
  const sent = window.fwThreadMedia.withUploads("see this", [{ upload_id: "att-item.jpg" }]);
  for (const message of [sent, "![Generated image](C:/state/media/result.png)", "file:///C:/repo/output%20image.jpg"]) {
    for (let i = 0; i < 2; i++) {
      window.fwRenderRichText(row, message);
      assert.equal(row.querySelectorAll("button.fw-media-thumb img").length, 1);
      const src = row.querySelector("img").getAttribute("src");
      if (message === sent) assert.equal(src, "/v1/media/local?path=%2Fv1%2Fuploads%2Fatt-item.jpg");
      else assert.match(src, /^\/v1\/media\/local\?path=/);
      assert.equal(row.querySelector("a"), null);
    }
  }
});
