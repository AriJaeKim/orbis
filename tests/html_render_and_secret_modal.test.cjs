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

  const fenced = w.__fwExtractVisualSpec("html-render", "<p>hi</p>");
  assert.equal(fenced.html, "<p>hi</p>");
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

  const frag = '<meta http-equiv="Content-Security-Policy" content="default-src *"><div>ok</div>';
  const builtFrag = w.__fwBuildSandboxedSrcdoc(frag);
  assert.match(builtFrag, /default-src 'none'/);
  assert.doesNotMatch(builtFrag, /default-src \*/);
  assert.match(builtFrag, /<div>ok<\/div>/);
});

test("createSandboxedVisualCardEl enforces sandbox=allow-scripts without allow-same-origin and bounds size", async (t) => {
  const w = dom(t);
  loadVisualHelpers(w);
  const calls = [];
  w.fetch = async (url, init) => {
    calls.push({ url, method: init.method, body: init.body });
    return reply({ ok: true, schema_version: 1 });
  };

  const card = w.__fwCreateSandboxedVisualCardEl({
    title: "Interactive Chart",
    height: 410,
    html: "<div><canvas id='chart'></canvas></div>",
  });
  w.document.body.appendChild(card);
  await tick();

  const iframe = card.querySelector(".fw-visual-iframe");
  assert.equal(iframe.getAttribute("sandbox"), "allow-scripts");
  assert.ok(!iframe.getAttribute("sandbox").includes("allow-same-origin"));
  assert.equal(iframe.style.height, "410px");
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "/v1/preview/html/validate");
  assert.equal(iframe.hidden, false);
  assert.match(iframe.srcdoc, /default-src 'none'/);

  // Oversized inline payload (> 512 KiB) is refused client-side without calling daemon.
  const hugeCard = w.__fwCreateSandboxedVisualCardEl({
    title: "Too Big",
    html: "<div>" + "a".repeat(512 * 1024 + 64) + "</div>",
  });
  await tick();
  assert.equal(calls.length, 1);
  assert.match(hugeCard.querySelector(".fw-visual-status").textContent, /size limit/i);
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
  assert.equal(iframe.hidden, false);
  assert.equal(source.hidden, true);

  btn.click();
  assert.equal(iframe.hidden, true);
  assert.equal(source.hidden, false);
  assert.equal(btn.textContent, "Show preview");

  btn.click();
  assert.equal(iframe.hidden, false);
  assert.equal(source.hidden, true);
  assert.equal(btn.textContent, "View source");
});

function secretPage(t, fetch) {
  const w = dom(t, '<button id="opener">Open chat</button>');
  const opener = w.document.getElementById("opener");
  opener.focus();
  Object.defineProperty(w.document, "hidden", { value: false });
  w.fetch = fetch;
  w.eval(
    read("assets/t3_visuals_and_secrets.js").replaceAll(
      'await import("./generated/v1-routes.js")',
      '({ V1_ROUTES: { getSecretsPending: "/pending", postSecretsIdSubmit: "/submit/{id}", postSecretsIdCancel: "/cancel/{id}" } })',
    ),
  );

  return { w, opener };
}

async function openSecretPrompt(t, fetch) {
  const { w, opener } = secretPage(t, fetch);
  await w.__fwPollPendingSecrets();
  const backdrop = w.document.getElementById("fwSecretPromptBackdrop");
  assert.ok(backdrop.classList.contains("is-open"));
  return { w, opener, backdrop, input: backdrop.querySelector(".fw-secret-input") };
}

function press(w, key, shiftKey = false) {
  const event = new w.KeyboardEvent("keydown", { key, shiftKey, bubbles: true, cancelable: true });
  w.document.activeElement.dispatchEvent(event);
  return event.defaultPrevented;
}

test("request_secret modal masks input, clears value on submit, and delivers out-of-band", async (t) => {
  const submitted = [];
  const { w, opener, backdrop, input } = await openSecretPrompt(t, async (url, init) => {
    if (url === "/pending") {
      return reply({
        pending: [
          {
            request_id: "req-42",
            label: "API Token",
            hint: "Paste your short-lived pairing code",
            delivery: "file",
          },
        ],
      });
    }
    submitted.push({ url, init });
    return reply({ ok: true }, 200);
  });
  assert.equal(backdrop.querySelector(".fw-secret-title").textContent, "API Token");
  assert.equal(backdrop.querySelector(".fw-secret-pill").textContent, "Private 0600 file");

  assert.equal(input.type, "password");
  assert.equal(input.autocomplete, "off");

  // Show/Hide toggle works.
  const showBtn = backdrop.querySelector('button[aria-label="Toggle visibility"]');
  showBtn.click();
  assert.equal(input.type, "text");
  showBtn.click();
  assert.equal(input.type, "password");

  // Submitting clears input immediately, posts with cache: "no-store", and closes modal.
  input.value = "super-secret-pin-9999";
  backdrop.querySelector("form").dispatchEvent(new w.Event("submit", { cancelable: true }));
  assert.equal(input.value, "");
  await tick();

  assert.equal(submitted.length, 1);
  assert.equal(submitted[0].url, "/submit/req-42");
  assert.equal(submitted[0].init.cache, "no-store");
  assert.equal(JSON.parse(submitted[0].init.body).value, "super-secret-pin-9999");
  assert.equal(backdrop.classList.contains("is-open"), false);
  assert.equal(w.document.activeElement, opener);
});

test("request_secret wraps Tab around enabled controls and Escape returns focus after cancellation", async (t) => {
  const calls = [];
  let confirmCancel;
  const { w, opener, backdrop, input } = await openSecretPrompt(t, async (url, init) => {
    if (url === "/pending") return reply({ pending: [{ request_id: "req-42" }] });
    calls.push([url, init.method]);
    return new Promise(resolve => { confirmCancel = resolve; });
  });
  const reveal = backdrop.querySelector('[aria-label="Toggle visibility"]');
  const submit = backdrop.querySelector('[type="submit"]');
  assert.equal(w.document.activeElement, input);
  assert.equal(press(w, "Tab", true), true);
  assert.equal(w.document.activeElement, submit);
  assert.equal(press(w, "Tab"), true);
  assert.equal(w.document.activeElement, input);
  assert.equal(press(w, "Tab"), false, "native Tab moves between controls");

  opener.focus();
  assert.equal(press(w, "Tab", true), true);
  assert.equal(w.document.activeElement, submit, "recovers focus from outside the prompt");
  assert.equal(press(w, "Escape"), true);
  await tick();
  assert.deepEqual(calls, [["/cancel/req-42", "POST"]]);
  assert.ok(backdrop.classList.contains("is-open"));
  assert.equal(w.document.activeElement, input, "disabling the focused action keeps focus in the prompt");
  assert.equal(press(w, "Tab", true), true);
  assert.equal(w.document.activeElement, reveal, "disabled actions are skipped while cancelling");
  assert.equal(press(w, "Tab"), true);
  assert.equal(w.document.activeElement, input);
  confirmCancel(reply({ ok: true }));
  await tick();
  assert.equal(backdrop.classList.contains("is-open"), false);
  assert.equal(w.document.activeElement, opener);
  assert.equal(press(w, "Tab"), false, "closed prompt releases the keyboard");
});

for (const first of ["script preview", "secret prompt"]) {
  test(`Escape closes only the secret prompt when the ${first} listener registered first`, async (t) => {
    let pending = [{ request_id: "earlier" }];
    const { w } = secretPage(t, async url => url === "/pending" ? reply({ pending }) : reply({ ok: true }));
    if (first === "secret prompt") {
      // The prompt installs its listener on first open and reuses it on later requests.
      await w.__fwPollPendingSecrets();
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
    const view = [...controls.querySelectorAll("button")].find(b => b.textContent === "View Update / Install Script");
    view.click();
    const preview = w.document.querySelector(".fw4-modal");
    const close = w.document.activeElement;
    assert.ok(preview.contains(close));

    pending = [{ request_id: "current" }];
    await w.__fwPollPendingSecrets({ force: true });
    const prompt = w.document.getElementById("fwSecretPromptBackdrop");
    const input = prompt.querySelector(".fw-secret-input");
    assert.equal(w.document.activeElement, input);
    const otherKeys = [];
    w.addEventListener("keydown", ev => otherKeys.push(ev.key), true);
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
  test(`a pending GET cannot reopen a secret prompt after ${action}`, async (t) => {
    const pending = [{ request_id: "req-42" }];
    let finishRead;
    const { w, opener, backdrop, input } = await openSecretPrompt(t, async () => reply({ pending }));
    w.fetch = async url => url === "/pending"
      ? { ok: true, json: () => new Promise(resolve => { finishRead = resolve; }) }
      : reply({ ok: true });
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

    w.fetch = async () => reply({ pending: [{ request_id: "new", label: "Next request" }] });
    await w.__fwPollPendingSecrets({ force: true });
    assert.ok(backdrop.classList.contains("is-open"));
    assert.equal(backdrop.querySelector(".fw-secret-title").textContent, "Next request");
    assert.equal(w.document.activeElement, input);
  });
}
