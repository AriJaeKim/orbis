const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");

const read = (file) => fs.readFileSync(path.join(__dirname, "../web", file), "utf8");
const html = require("./support/web_page.cjs").dashboardPage().replaceAll("\r\n", "\n");
const tick = () => new Promise((resolve) => setImmediate(resolve));
const reply = (data, status = 200) => ({ ok: status < 400, status, json: async () => data });

function dom(t, source = "") {
  const { window } = new JSDOM(source, { url: "http://test.invalid", runScripts: "outside-only" });
  t.after(() => window.close());
  return window;
}

function deliveredPreview(w, frame) {
  assert.equal(frame.getAttribute("sandbox"), "allow-scripts");
  assert.equal(frame.hasAttribute("srcdoc"), false);
  const url = new URL(frame.src);
  assert.equal(url.pathname, "/assets/preview-frame.html");
  const deliveries = [];
  const send = (source, preview) => w.dispatchEvent(new w.MessageEvent("message", {
    source, origin: "null", data: { preview }, ports: [{ postMessage: html => deliveries.push(html) }],
  }));
  send(w, url.hash);
  send(frame.contentWindow, "#wrong");
  assert.equal(deliveries.length, 0);
  send(frame.contentWindow, url.hash);
  assert.equal(deliveries.length, 1);
  return deliveries[0];
}

function loadVisualHelpers(w) {
  const start = html.indexOf("  const PREVIEW_MIN_HEIGHT_PX = 160;");
  const end = html.indexOf("  function appendInlineRich(parent, text) {", start);
  assert.ok(start >= 0 && end > start, "visual helper block in web/index.html");
  const slice = html
    .slice(start, end)
    .replace('import("./assets/generated/v1-routes.js")', "window.routes")
    .replace("window.__fwIsSafeMediaUrl = isSafeMediaUrl;", "")
    .replace("window.__fwIsValidThreadLinkId = isValidThreadLinkId;", "");
  w.eval(slice + "\nwindow.loadStaticPreview = loadSandboxedVisual;");
  w.routes = { V1_ROUTES: { postPreviewHtmlPrepare: "/v1/preview/html/prepare" } };
  w.eval(read("assets/html_preview_card.js").replace('import("./generated/v1-routes.js")', "window.routes"));
}

test("extractVisualSpec parses html_render/html_preview payloads and clamps height", (t) => {
  const w = dom(t);
  loadVisualHelpers(w);
  const jsonSpec = w.__fwExtractVisualSpec(
    "json",
    JSON.stringify({
      orbis_html_preview: true,
      type: "orbis_html_preview",
      title: "Latency Chart",
      height: 1200,
      html: "<canvas id='c'></canvas>",
    }),
  );
  assert.equal(jsonSpec.title, "Latency Chart");
  assert.equal(jsonSpec.height, 720);
  assert.equal(jsonSpec.html, "<canvas id='c'></canvas>");

  const minClamped = w.__fwExtractVisualSpec(
    "",
    JSON.stringify({ type: "orbis_html_render", height: 40, html: "<div>ok</div>" }),
  );
  assert.equal(minClamped.height, 160);
  assert.equal(w.__fwExtractVisualSpec("html-render", "<p>hi</p>").html, "<p>hi</p>");
  assert.equal(w.__fwExtractVisualSpec("js", "console.log(1)"), null);
});

test("buildSandboxedSrcdoc injects strict CSP and strips smuggled CSP metas", (t) => {
  const w = dom(t);
  loadVisualHelpers(w);
  const fullDoc =
    '<!-- orbis_html_preview --><!doctype html><html><head>' +
    '<meta http-equiv="Content-Security-Policy" content="default-src *">' +
    "</head><body><h1>Chart</h1></body></html>";
  const builtFull = w.__fwBuildSandboxedSrcdoc(fullDoc);
  assert.match(builtFull, /default-src 'none'/);
  assert.match(builtFull, /connect-src 'none'/);
  assert.match(builtFull, /frame-src 'none'/);
  assert.match(builtFull, /object-src 'none'/);
  assert.doesNotMatch(builtFull, /default-src \*/);
  assert.doesNotMatch(builtFull, /orbis_html_preview/);

  const builtFrag = w.__fwBuildSandboxedSrcdoc('<meta http-equiv="Content-Security-Policy" content="default-src *"><div>ok</div>');
  assert.match(builtFrag, /default-src 'none'/);
  assert.doesNotMatch(builtFrag, /default-src \*/);
});

test("createSandboxedVisualCardEl enforces sandbox=allow-scripts without allow-same-origin and bounds size", async (t) => {
  const w = dom(t);
  loadVisualHelpers(w);
  const calls = [];
  w.fetch = async (url, init) => {
    calls.push({ url, method: init.method, body: init.body });
    return reply({ ok: true, schema_version: 1 });
  };
  const card = w.__fwCreateSandboxedVisualCardEl({ title: "Interactive Chart", height: 410, html: "<div><canvas id='chart'></canvas></div>" });
  w.document.body.appendChild(card);
  await tick();
  const iframe = card.querySelector(".fw-visual-iframe");
  assert.equal(iframe.getAttribute("sandbox"), "allow-scripts");
  assert.equal(iframe.style.height, "410px");
  assert.equal(calls.length, 1);

  const hugeCard = w.__fwCreateSandboxedVisualCardEl({ title: "Too Big", html: "<div>" + "a".repeat(2 * 1024 * 1024 + 64) + "</div>" });
  await tick();
  assert.equal(calls.length, 1);
  assert.equal(hugeCard.querySelector(".fw-visual-iframe").hidden, true);
});

test("visual source toggle switches between sandboxed iframe and raw source", async (t) => {
  const w = dom(t);
  loadVisualHelpers(w);
  w.fetch = async () => reply({ ok: true, sandbox: "allow-scripts", srcdoc: w.__fwBuildSandboxedSrcdoc("<p>ok</p>") });
  w.eval(read("assets/t3_visuals_and_secrets.js"));
  const card = w.__fwCreateSandboxedVisualCardEl({ title: "Toggle Test", html: "<div>ok</div>" });
  w.document.body.appendChild(card);
  await tick();
  const iframe = card.querySelector(".fw-visual-iframe");
  const source = card.querySelector(".fw-visual-source");
  const btn = card.querySelector(".fw-visual-toggle-btn");
  btn.click();
  assert.equal(iframe.hidden, true);
  assert.equal(source.hidden, false);
  btn.click();
  assert.equal(iframe.hidden, false);
  assert.equal(source.hidden, true);
});

test("dashboard uses prepared HTML only under the fixed sandbox", async (t) => {
  const w = dom(t);
  loadVisualHelpers(w);
  w.routes = { V1_ROUTES: { postPreviewHtmlPrepare: "/prepare" } };
  const calls = [];
  let sandbox = "allow-scripts";
  w.fwPrivateFetch = async (url, options) => {
    calls.push([url, options.method, JSON.parse(options.body)]);
    return reply({ ok: true, sandbox, srcdoc: w.__fwBuildSandboxedSrcdoc("<html>locked</html>") });
  };
  const spec = { title: "Demo", html: "<html>original</html>" };
  const card = w.__fwCreateSandboxedVisualCardEl(spec);
  await tick();
  assert.deepEqual(calls, [["/prepare", "POST", spec]]);
  w.document.body.append(card);
  assert.equal(deliveredPreview(w, card.querySelector("iframe")), w.__fwBuildSandboxedSrcdoc("<html>locked</html>"));
  assert.equal(card.querySelector("code").textContent, spec.html);
  sandbox = "allow-scripts allow-same-origin";
  const refused = w.__fwCreateSandboxedVisualCardEl(spec);
  await tick();
  assert.equal(refused.querySelector("iframe").hasAttribute("src"), false);
});

test("static cards use locked daemon output and sanitize validation-only HTML", async t => {
  const w = dom(t);
  loadVisualHelpers(w);
  const card = w.document.createElement("div");
  card.innerHTML = '<iframe hidden></iframe><span class="fw-visual-title">demo</span>' +
    '<p class="fw-visual-status"></p><pre class="fw-visual-source" hidden><code></code></pre>';
  const frame = card.querySelector("iframe");
  frame.className = "fw-visual-iframe";
  w.document.body.append(card);
  card.querySelector("code").textContent = '<html><base href="/"><p>original</p></html>';
  const srcdoc = w.__fwBuildSandboxedSrcdoc("<p>prepared</p>");
  const prepared = { ok: true, sandbox: "allow-scripts", srcdoc };
  for (const result of [{ ...prepared, sandbox: "allow-same-origin" }, { ...prepared, srcdoc: "<p>unlocked</p>" }]) {
    w.fwPrivateFetch = async () => reply(result);
    await w.loadStaticPreview(card);
    assert.equal(frame.hasAttribute("src"), false);
  }
  w.fwPrivateFetch = async () => reply(prepared);
  await w.loadStaticPreview(card);
  assert.equal(deliveredPreview(w, frame), srcdoc);
  w.fwPrivateFetch = async url => url.endsWith("/prepare") ? reply({}, 404) : reply({ ok: true });
  await w.loadStaticPreview(card);
  assert.equal(deliveredPreview(w, frame), w.__fwBuildSandboxedSrcdoc("<html><p>original</p></html>"));
});

test("zoom probes local image dimensions once, leaving T3 sources alone", async (t) => {
  const w = dom(t, "<button><img></button>");
  w.eval(read("assets/thread_documents.js").replace('import("./generated/v1-routes.js")', "window.routes"));
  w.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  w.HTMLDialogElement.prototype.close = function () {
    this.open = false;
    this.dispatchEvent(new w.Event("close"));
  };
  w.routes = { V1_ROUTES: { getMediaLocal: "/local", getMediaProbe: "/probe" } };
  const calls = [];
  w.fwPrivateFetch = async url => {
    calls.push(url);
    return reply({ ok: true, kind: "image", width: 120, height: 80 });
  };
  const zoom = url => w.fwThreadDocuments.zoom(w.document.querySelector("button"),
    w.document.createElement("img"), url, "sample.png");
  zoom("/local?path=a%20b.png");
  zoom("/attachments/image");
  await tick();
  assert.deepEqual(calls, ["/probe?path=a%20b.png"]);
  assert.equal(w.document.querySelector("dialog span").textContent, "120 \u00d7 80");
});

function secretPage(t, fetch) {
  const w = dom(t, '<button id="opener">Open chat</button><button id="outside">Outside</button>');
  const opener = w.document.getElementById("opener");
  opener.focus();
  Object.defineProperty(w.document, "hidden", { value: false, configurable: true });
  w.fetch = fetch;
  w.eval(
    read("assets/t3_visuals_and_secrets.js").replaceAll(
      'await import("./generated/v1-routes.js")',
      '({ V1_ROUTES: { getSecretsPending: "/pending", postSecretsIdSubmit: "/submit/{id}", postSecretsIdCancel: "/cancel/{id}" } })',
    ),
  );
  return { w, opener };
}

async function openSecretPrompt(t, fetch, reqId = "req-42") {
  const { w, opener } = secretPage(t, fetch);
  const opened = await w.__fwOpenSecretModal(reqId);
  assert.equal(opened, true);
  const backdrop = w.document.getElementById("fwSecretPromptBackdrop");
  assert.ok(backdrop.classList.contains("is-open"));
  return { w, opener, backdrop, input: backdrop.querySelector(".fw-secret-input") };
}

function press(w, key, shiftKey = false) {
  const event = new w.KeyboardEvent("keydown", { key, shiftKey, bubbles: true, cancelable: true });
  w.document.activeElement.dispatchEvent(event);
  return event.defaultPrevented;
}

test("pollPendingSecrets does not implicitly open pending[0]; __fwOpenSecretModal opens exact request_id and rejects stale replacement", async (t) => {
  const pending = [
    { request_id: "req-1", label: "First", delivery: "file" },
    { request_id: "req-2", label: "Second", delivery: "token" },
  ];
  const { w } = secretPage(t, async () => reply({ ok: true, pending }));
  await w.__fwPollPendingSecrets({ force: true });
  assert.equal(w.document.getElementById("fwSecretPromptBackdrop"), null, "poll must not auto-open pending[0]");

  assert.equal(await w.__fwOpenSecretModal("missing"), false);
  assert.equal(await w.__fwOpenSecretModal("req-2"), true);
  const backdrop = w.document.getElementById("fwSecretPromptBackdrop");
  assert.equal(backdrop.querySelector(".fw-secret-title").textContent, "Second");
  assert.equal(backdrop.querySelector(".fw-secret-pill").textContent, "One-shot token");

  // Reject stale replacement while req-2 is open
  assert.equal(await w.__fwOpenSecretModal("req-1"), false);
  assert.equal(backdrop.querySelector(".fw-secret-title").textContent, "Second");
});

test("request_secret modal restores password on reveal release, wipes before fetch and on blur", async (t) => {
  let valueAtFetch = null;
  const submitted = [];
  const { w, opener, backdrop, input } = await openSecretPrompt(t, async (url, init) => {
    if (url === "/pending") {
      return reply({ ok: true, pending: [{ request_id: "req-42", label: "API Token", hint: "Short-lived", delivery: "file" }] });
    }
    valueAtFetch = input.value;
    submitted.push({ url, init });
    return reply({ ok: true }, 200);
  });

  const revealBtn = backdrop.querySelector('button[aria-label="Hold to reveal"]');
  assert.equal(input.type, "password");
  revealBtn.dispatchEvent(new w.Event("pointerdown"));
  assert.equal(input.type, "text");
  revealBtn.dispatchEvent(new w.Event("pointerup"));
  assert.equal(input.type, "password");

  // Blur with relatedTarget === null (WebKit/Safari click on Submit/Reveal) must NOT wipe
  input.value = "keep-safari-click";
  input.dispatchEvent(new w.FocusEvent("blur", { relatedTarget: null }));
  assert.equal(input.value, "keep-safari-click");

  // Window blur wipes value
  w.dispatchEvent(new w.Event("blur"));
  assert.equal(input.value, "");

  // Blur leaving modal to outside element wipes value
  input.value = "temp-secret";
  input.dispatchEvent(new w.FocusEvent("blur", { relatedTarget: w.document.getElementById("outside") }));
  assert.equal(input.value, "");

  // Submit wipes input.value BEFORE await fetch(...)
  input.value = "super-secret-pin-9999";
  backdrop.querySelector("form").dispatchEvent(new w.Event("submit", { cancelable: true }));
  assert.equal(input.value, "");
  await tick();

  assert.equal(valueAtFetch, "");
  assert.equal(submitted.length, 1);
  assert.equal(submitted[0].url, "/submit/req-42");
  assert.equal(submitted[0].init.credentials, "same-origin");
  assert.equal(submitted[0].init.cache, "no-store");
  assert.equal(submitted[0].init.redirect, "error");
  assert.equal(submitted[0].init.headers.Authorization, undefined);
  assert.equal(submitted[0].init.headers["X-FW-Run-Id"], undefined);
  assert.equal(JSON.parse(submitted[0].init.body).value, "super-secret-pin-9999");
  assert.equal(backdrop.classList.contains("is-open"), false);
  assert.equal(w.document.activeElement, opener);
});

test("request_secret wraps Tab around enabled controls and Escape cancels and wipes", async (t) => {
  const calls = [];
  let confirmCancel;
  const { w, opener, backdrop, input } = await openSecretPrompt(t, async (url, init) => {
    if (url === "/pending") return reply({ ok: true, pending: [{ request_id: "req-42" }] });
    calls.push([url, init.method]);
    return new Promise((resolve) => { confirmCancel = resolve; });
  });
  const reveal = backdrop.querySelector('[aria-label="Hold to reveal"]');
  const submit = backdrop.querySelector('[type="submit"]');
  assert.equal(w.document.activeElement, input);
  assert.equal(press(w, "Tab", true), true);
  assert.equal(w.document.activeElement, submit);
  assert.equal(press(w, "Tab"), true);
  assert.equal(w.document.activeElement, input);

  input.value = "wipe-on-esc";
  assert.equal(press(w, "Escape"), true);
  assert.equal(input.value, "");
  await tick();
  assert.deepEqual(calls, [["/cancel/req-42", "POST"]]);
  assert.equal(press(w, "Tab", true), true);
  assert.equal(w.document.activeElement, reveal);
  confirmCancel(reply({ ok: true }));
  await tick();
  assert.equal(backdrop.classList.contains("is-open"), false);
  assert.equal(w.document.activeElement, opener);
});

test("request_secret handles 403 owner_session_required, owner_enrollment_required, and 503 replies_stopped cleanly", async (t) => {
  for (const [status, code, pattern] of [
    [403, "owner_session_required", /Owner sign-in required/],
    [403, "owner_enrollment_required", /Confirm ownership/],
    [503, "replies_stopped", /Emergency Stop/],
  ]) {
    const { w, backdrop, input } = await openSecretPrompt(t, async (url) => {
      if (url === "/pending") return reply({ ok: true, pending: [{ request_id: "req-42" }] });
      if (url === "/submit/req-42") return reply({ ok: false, error: { code } }, status);
      return reply({ ok: true }, 200);
    });
    input.value = "secret-val";
    backdrop.querySelector("form").dispatchEvent(new w.Event("submit", { cancelable: true }));
    await tick();
    assert.equal(input.value, "");
    assert.ok(backdrop.classList.contains("is-open"));
    assert.match(backdrop.querySelector(".fw-secret-err").textContent, pattern);
    // Cancel remains enabled even under 503 replies_stopped
    const cancelBtn = [...backdrop.querySelectorAll("button")].find((b) => b.textContent === "Cancel");
    assert.equal(cancelBtn.disabled, false);
    cancelBtn.click();
    await tick();
    assert.equal(backdrop.classList.contains("is-open"), false);
  }
});

test("concurrent polls coalesce onto one in-flight request", async (t) => {
  let fetches = 0;
  let release;
  const { w } = secretPage(t, () => {
    fetches++;
    return new Promise((resolve) => { release = () => resolve(reply({ ok: true, pending: [{ request_id: "req-9" }] })); });
  });
  const p1 = w.__fwPollPendingSecrets({ force: true });
  const p2 = w.__fwPollPendingSecrets();
  await tick();
  assert.equal(fetches, 1);
  release();
  await Promise.all([p1, p2]);
  assert.equal(fetches, 1);
  assert.equal(await w.__fwOpenSecretModal("req-9"), true);
});

for (const first of ["script preview", "secret prompt"]) {
  test(`Escape closes only the secret prompt when the ${first} listener registered first`, async (t) => {
    let pending = [{ request_id: "earlier" }];
    const { w } = secretPage(t, async (url) => (url === "/pending" ? reply({ pending }) : reply({ ok: true })));
    if (first === "secret prompt") {
      await w.__fwPollPendingSecrets({ force: true });
      assert.equal(await w.__fwOpenSecretModal("earlier"), true);
      const earlier = w.document.querySelector("#fwSecretPromptBackdrop.is-open");
      assert.ok(earlier);
      pending = [];
      await w.__fwPollPendingSecrets({ force: true });
      assert.equal(earlier.classList.contains("is-open"), false);
    }

    w.ORBIS_PACING_MODES = require("./pacing_modes_fixture.cjs").ORBIS_PACING_MODES;
    w.eval(require("./support/web_page.cjs").bundle("w4-controls-suite.js"));
    const controls = w.FW_WAVE4_CONTROLS.createInstallScriptControl("codex");
    w.document.body.append(controls);
    const view = [...controls.querySelectorAll("button")].find((b) => b.textContent === "View Update / Install Script");
    view.click();
    const preview = w.document.querySelector(".fw4-modal");
    const close = w.document.activeElement;
    assert.ok(preview.contains(close));

    pending = [{ request_id: "current" }];
    await w.__fwPollPendingSecrets({ force: true });
    assert.equal(await w.__fwOpenSecretModal("current"), true);
    const prompt = w.document.getElementById("fwSecretPromptBackdrop");
    const input = prompt.querySelector(".fw-secret-input");
    assert.equal(w.document.activeElement, input);
    const otherKeys = [];
    w.addEventListener("keydown", (ev) => otherKeys.push(ev.key), true);
    for (const guard of ["isComposing", "defaultPrevented"]) {
      for (const key of ["Escape", "Tab"]) {
        const event = new w.KeyboardEvent("keydown", {
          key, bubbles: true, cancelable: true, shiftKey: key === "Tab", isComposing: guard === "isComposing",
        });
        if (guard === "defaultPrevented") event.preventDefault();
        input.dispatchEvent(event);
        await tick();
        assert.ok(preview.isConnected, `${guard} ${key} must leave the preview open`);
        assert.ok(prompt.classList.contains("is-open"));
        assert.equal(w.document.activeElement, input);
        assert.equal(event.defaultPrevented, guard === "defaultPrevented");
        assert.deepEqual(otherKeys, [], `${guard} ${key} must not reach later listeners`);
      }
    }

    // Occluded prompt ignores Escape so later listeners see it and prompt stays open
    w.__fwLayerOccluded = (el) => el === prompt;
    const occludedKeys = [];
    const onOccluded = (ev) => { occludedKeys.push(ev.key); ev.stopImmediatePropagation(); };
    w.addEventListener("keydown", onOccluded, true);
    assert.equal(press(w, "Escape"), false);
    w.removeEventListener("keydown", onOccluded, true);
    assert.ok(prompt.classList.contains("is-open"));
    assert.deepEqual(occludedKeys, ["Escape"]);
    otherKeys.length = 0;
    w.__fwLayerOccluded = () => false;

    assert.equal(press(w, "Escape"), true);
    await tick();
    assert.equal(prompt.classList.contains("is-open"), false);
    assert.ok(preview.isConnected, "the underlying preview stays open");
    assert.equal(w.document.activeElement, close);
    assert.deepEqual(otherKeys, [], "later window listeners do not handle the same Escape");

    assert.equal(press(w, "Escape"), true);
    assert.equal(preview.isConnected, false);
    assert.equal(w.document.activeElement, view);
    assert.deepEqual(otherKeys, ["Escape"]);
  });
}

for (const action of ["cancel", "submit"]) {
  test(`a stale in-flight GET /pending cannot reopen or repopulate a secret prompt after ${action}`, async (t) => {
    const pending = [{ request_id: "req-42" }];
    let finishRead;
    const { w, opener, backdrop, input } = await openSecretPrompt(t, async () => reply({ pending }));
    w.fetch = async (url) => (url === "/pending"
      ? { ok: true, json: () => new Promise((resolve) => { finishRead = resolve; }) }
      : reply({ ok: true }));
    const poll = w.__fwPollPendingSecrets({ force: true });
    await tick();
    input.value = "example";
    backdrop.querySelector(action === "cancel" ? ".fw-secret-actions button" : '[type="submit"]').click();
    await tick();
    assert.equal(backdrop.classList.contains("is-open"), false);
    finishRead({ pending });
    await poll;
    assert.equal(backdrop.classList.contains("is-open"), false);
    assert.equal(w.document.activeElement, opener);
    assert.equal(w.__fwGetPendingSecrets().length, 0);
  });
}

test("cancelling via __fwCancelSecretPrompt invalidates in-flight GET /pending so cancelled secret cannot resurrect", async (t) => {
  const pending = [{ request_id: "req-inbox-1", label: "Deploy Token", delivery: "file" }];
  let finishStaleGet;
  let getCount = 0;
  const { w } = secretPage(t, async (url) => {
    if (url === "/pending") {
      getCount++;
      if (getCount === 1) return reply({ ok: true, pending });
      return { ok: true, status: 200, json: () => new Promise((resolve) => { finishStaleGet = resolve; }) };
    }
    if (url === "/cancel/req-inbox-1") return reply({ ok: true }, 200);
    return reply({ ok: true }, 200);
  });
  await w.__fwPollPendingSecrets({ force: true });
  assert.equal(w.__fwGetPendingSecrets().length, 1);

  const stalePoll = w.__fwPollPendingSecrets({ force: true });
  await tick();
  const res = await w.__fwCancelSecretPrompt("req-inbox-1");
  assert.equal(res.ok, true);
  assert.equal(w.__fwGetPendingSecrets().length, 0);

  finishStaleGet({ ok: true, pending });
  await stalePoll;
  assert.equal(w.__fwGetPendingSecrets().length, 0);
});

test("404/409 already-closed submit notifies pending-secrets listeners immediately", async (t) => {
  for (const [status, code] of [
    [404, "secret_request_not_found"],
    [409, "secret_request_not_pending"],
  ]) {
    const events = [];
    const { w, backdrop, input } = await openSecretPrompt(t, async (url) => {
      if (url === "/pending") return reply({ ok: true, pending: [{ request_id: "req-42" }] });
      return reply({ ok: false, error: { code } }, status);
    });
    w.addEventListener("fw:pending-secrets-changed", (ev) => events.push([...ev.detail.pending]));
    input.value = "already-closed-secret";
    backdrop.querySelector("form").dispatchEvent(new w.Event("submit", { cancelable: true }));
    await tick();
    assert.equal(backdrop.classList.contains("is-open"), false);
    assert.equal(w.__fwGetPendingSecrets().length, 0);
    assert.deepEqual(events, [[]]);
  }
});
