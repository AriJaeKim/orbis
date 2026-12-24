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

test("request_secret modal masks input, clears value on submit, and delivers out-of-band", async (t) => {
  const w = dom(t);
  Object.defineProperty(w.document, "hidden", { value: false });
  const submitted = [];
  w.fetch = async (url, init) => {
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
  };

  w.eval(
    read("assets/t3_visuals_and_secrets.js").replaceAll(
      'await import("./generated/v1-routes.js")',
      '({ V1_ROUTES: { getSecretsPending: "/pending", postSecretsIdSubmit: "/submit/{id}", postSecretsIdCancel: "/cancel/{id}" } })',
    ),
  );

  await w.__fwPollPendingSecrets();
  const backdrop = w.document.getElementById("fwSecretPromptBackdrop");
  assert.ok(backdrop.classList.contains("is-open"));
  assert.equal(backdrop.querySelector(".fw-secret-title").textContent, "API Token");
  assert.equal(backdrop.querySelector(".fw-secret-pill").textContent, "Private 0600 file");

  const input = backdrop.querySelector(".fw-secret-input");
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
});
