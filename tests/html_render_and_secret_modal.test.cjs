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

function loadVisualHelpers(w) {
  const start = html.indexOf("  const PREVIEW_MIN_HEIGHT_PX = 160;");
  const end = html.indexOf("  function appendInlineRich(parent, text) {", start);
  assert.ok(start >= 0 && end > start, "visual helper block in web/index.html");
  const slice = html
    .slice(start, end)
    .replace("window.__fwIsSafeMediaUrl = isSafeMediaUrl;", "")
    .replace("window.__fwIsValidThreadLinkId = isValidThreadLinkId;", "");
  w.eval(slice);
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

  const hugeCard = w.__fwCreateSandboxedVisualCardEl({ title: "Too Big", html: "<div>" + "a".repeat(512 * 1024 + 64) + "</div>" });
  await tick();
  assert.equal(calls.length, 1);
  assert.equal(hugeCard.querySelector(".fw-visual-iframe").hidden, true);
});

test("visual source toggle switches between sandboxed iframe and raw source", async (t) => {
  const w = dom(t);
  loadVisualHelpers(w);
  w.fetch = async () => reply({ ok: true, schema_version: 1 });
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

  // Blur leaving modal wipes value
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
