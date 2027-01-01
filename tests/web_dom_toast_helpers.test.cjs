"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const { bundle, rawPage, scriptBlocks } = require("./support/web_page.cjs");
const domHelpers = require("../web/assets/dom_helpers.js");

const ROOT = path.join(__dirname, "..");
const readRepo = (rel) => fs.readFileSync(path.join(ROOT, rel), "utf8");

const CLASS_TEXT_FILES = [
  "web/assets/ai_routing.js",
  "web/assets/auth_init_card.js",
  "web/assets/bundles/import-export/01-check.js",
  "web/assets/bundles/parallel-lanes.js",
  "web/assets/bundles/rag-visual/01-svgns.js",
  "web/assets/bundles/tour/01-copy.js",
  "web/assets/bundles/ux-w2/01-fwx-w2-demo.js",
  "web/assets/bundles/ux-w4/01-fwx-w4-demo.js",
  "web/assets/bundles/w5/01-svg-ns.js",
];

const TEXT_CLASS_FILES = [
  "web/assets/connect_onboarding.js",
  "web/assets/onboarding_cards.js",
  "web/assets/operator_panel.js",
  "web/assets/oss_onboarding.js",
  "web/assets/pack_provenance.js",
  "web/assets/pairing_approval.js",
  "web/assets/t3_approval_cards.js",
];

const PROPS_FILES = [
  "web/assets/delivery_panel.js",
  "web/assets/estop_banner.js",
  "web/assets/hooks_loops_controller.js",
  "web/assets/mcp_servers_panel.js",
  "web/assets/ops_panels.js",
  "web/assets/review_process_ui.js",
  "web/assets/safety_guardrails_panel.js",
  "web/assets/safety_hooks_panel.js",
  "web/assets/bundles/auto-mode-pr4-ui.js",
  "web/assets/bundles/w4-controls-suite/01-version.js",
];

const TOAST_CONSUMER_FILES = [
  "web/assets/bundles/auto-mode-pr4-ui.js",
  "web/assets/bundles/custom-config/01-custom-config-storage-key.js",
  "web/assets/bundles/phone-settings.js",
  "web/assets/bundles/steer-queue/01-mode-key.js",
  "web/assets/bundles/ux-w2/01-fwx-w2-demo.js",
  "web/assets/bundles/ux5/01-fwx-demo.js",
  "web/assets/bundles/wave-de-controls.js",
];

test("fwElClassText and fwElTextClass keep distinct argument order and arity", (t) => {
  const dom = new JSDOM("<!doctype html><html><body></body></html>");
  t.after(() => dom.window.close());
  const doc = dom.window.document;

  assert.equal(domHelpers.fwElClassText.length, 3);
  assert.equal(domHelpers.fwElTextClass.length, 3);
  assert.equal(domHelpers.fwElProps.length, 3);
  assert.equal(domHelpers.fwDocElProps.length, 4);

  const byClassFirst = domHelpers.fwElClassText("span", "pill is-ok", "Online", doc);
  const byTextFirst = domHelpers.fwElTextClass("span", "Online", "pill is-ok", doc);
  assert.equal(byClassFirst.tagName, "SPAN");
  assert.equal(byClassFirst.className, "pill is-ok");
  assert.equal(byClassFirst.textContent, "Online");
  assert.equal(byTextFirst.tagName, "SPAN");
  assert.equal(byTextFirst.textContent, "Online");
  assert.equal(byTextFirst.className, "pill is-ok");

  // Passing identical positional strings proves (tag, cls, text) is never conflated with (tag, text, cls).
  const a = domHelpers.fwElClassText("div", "first-slot", "second-slot", doc);
  const b = domHelpers.fwElTextClass("div", "first-slot", "second-slot", doc);
  assert.equal(a.className, "first-slot");
  assert.equal(a.textContent, "second-slot");
  assert.equal(b.textContent, "first-slot");
  assert.equal(b.className, "second-slot");

  // Nullish text/class handling and numeric zero preservation.
  const zeroNode = domHelpers.fwElClassText("strong", null, 0, doc);
  assert.equal(zeroNode.className, "");
  assert.equal(zeroNode.textContent, "0");
  const emptyText = domHelpers.fwElTextClass("p", null, "muted", doc);
  assert.equal(emptyText.textContent, "");
  assert.equal(emptyText.className, "muted");
});

test("fwDocElProps and fwElProps build safe DOM trees and block raw markup or inline script attributes", (t) => {
  const dom = new JSDOM("<!doctype html><html><body></body></html>", { runScripts: "outside-only" });
  t.after(() => dom.window.close());
  const win = dom.window;
  win.eval(readRepo("web/assets/dom_helpers.js"));

  let clicks = 0;
  const child = win.fwElClassText("em", "accent", "child");
  const btn = win.fwElProps("button", {
    id: "saveBtn",
    class: "mini-btn",
    type: "button",
    disabled: false,
    style: "padding:4px;",
    dataset: { lane: "w12b", __proto__: "ignored" },
    attrs: { "aria-checked": "true", onclick: "alert(1)", innerHTML: "<b>bad</b>" },
    props: { title: "Save changes", outerHTML: "<b>bad</b>" },
    on: { click: () => { clicks += 1; } },
    role: "switch",
    innerHTML: "<img src=x onerror=alert(1)>",
    srcdoc: "<script>alert(1)</script>",
  }, ["Save ", child, null, undefined, false]);

  assert.equal(btn.id, "saveBtn");
  assert.equal(btn.className, "mini-btn");
  assert.equal(btn.type, "button");
  assert.equal(btn.title, "Save changes");
  assert.equal(btn.dataset.lane, "w12b");
  assert.equal(btn.getAttribute("role"), "switch");
  assert.equal(btn.getAttribute("aria-checked"), "true");
  assert.equal(btn.getAttribute("onclick"), null);
  assert.equal(btn.getAttribute("srcdoc"), null);
  assert.ok(!btn.innerHTML.includes("<img"), "blocked raw markup injection");
  assert.equal(btn.textContent, "Save child");
  btn.click();
  assert.equal(clicks, 1);

  // Rejects non-function on* string handlers at top-level props and nested props sub-object.
  const div = win.fwDocElProps(win.document, "div", {
    onclick: "evil()",
    props: { onmouseover: "evil2()", title: "ok" },
    text: "Safe",
  });
  assert.equal(div.getAttribute("onclick"), null);
  assert.equal(div.onclick, null);
  assert.equal(div.onmouseover, null);
  assert.equal(div.title, "ok");
  assert.equal(div.textContent, "Safe");

  // HTML boolean attributes (including required: "") route through setAttribute(key, "").
  const reqInput = win.fwDocElProps(win.document, "input", { type: "number", required: "" });
  assert.equal(reqInput.hasAttribute("required"), true);
  assert.equal(reqInput.required, true);
  assert.equal(reqInput.checkValidity(), false);

  const optInput = win.fwDocElProps(win.document, "input", {
    type: "number",
    required: false,
    disabled: null,
  });
  assert.equal(optInput.hasAttribute("required"), false);
  assert.equal(optInput.required, false);
  assert.equal(optInput.hasAttribute("disabled"), false);
  assert.equal(optInput.disabled, false);

  const disBtn = win.fwDocElProps(win.document, "button", { type: "button", disabled: true });
  assert.equal(disBtn.hasAttribute("disabled"), true);
  assert.equal(disBtn.disabled, true);
});

test("wave-abc-logo exposes canonical window.fwToast with showToast delegation and #toast DOM fallback", (t) => {
  const waveToastSrc = readRepo("web/assets/bundles/wave-abc-logo/01-toast.js");
  const slice = waveToastSrc.slice(
    waveToastSrc.indexOf("function toast(msg)"),
    waveToastSrc.indexOf("const WAVE_API_TIMEOUT_MS"),
  );

  // 1. Delegates to window.showToast when present.
  const delegated = [];
  const ctx1 = { window: { showToast: (m) => delegated.push(m) }, document: {} };
  ctx1.window.window = ctx1.window;
  vm.runInNewContext(slice, ctx1);
  assert.equal(typeof ctx1.window.fwToast, "function");
  ctx1.window.fwToast("Saved policy");
  assert.deepEqual(delegated, ["Saved policy"]);

  // 2. Falls back to #toast DOM node and clears is-open on timer when showToast is absent.
  const dom = new JSDOM('<!doctype html><html><body><div id="toast"></div></body></html>');
  t.after(() => dom.window.close());
  const timers = [];
  const toastEl = dom.window.document.getElementById("toast");
  const ctx2 = {
    window: {},
    document: dom.window.document,
    setTimeout: (fn, ms) => { const tok = { fn, ms }; timers.push(tok); return tok; },
    clearTimeout: (tok) => { tok.cleared = true; },
  };
  vm.runInNewContext(slice, ctx2);
  ctx2.window.fwToast("First notice");
  assert.equal(toastEl.textContent, "First notice");
  assert.equal(toastEl.classList.contains("is-open"), true);
  assert.equal(timers.length, 1);
  ctx2.window.fwToast("Second notice");
  assert.equal(timers[0].cleared, true);
  assert.equal(toastEl.textContent, "Second notice");
  timers[1].fn();
  assert.equal(toastEl.classList.contains("is-open"), false);
});

test("all 7 other bundle toast copies delegate to window.fwToast and all 25 DOM files wire signature-matched helpers", () => {
  for (const rel of TOAST_CONSUMER_FILES) {
    const src = readRepo(rel);
    assert.match(src, /\bwindow\.fwToast\b/, `${rel} must delegate toast(msg) to window.fwToast`);
    const match = src.match(/function toast\(msg\)\s*\{[\s\S]*?\n  \}/) || src.match(/function toast\(msg\)\s*\{[^\n]+\}/);
    assert.ok(match, `${rel} must retain local toast(msg) wrapper for bundle callers`);
    const received = [];
    const sandbox = { window: { fwToast: (m) => received.push(m) } };
    vm.runInNewContext(match[0] + "\ntoast('ping');", sandbox);
    assert.deepEqual(received, ["ping"], `${rel} toast(msg) must invoke window.fwToast`);
  }

  for (const rel of CLASS_TEXT_FILES) {
    const src = readRepo(rel);
    assert.match(src, /\bfwElClassText\b/, `${rel} must wire fwElClassText`);
    assert.doesNotMatch(src, /\bfwElTextClass\b/, `${rel} must not conflate fwElTextClass`);
  }
  for (const rel of TEXT_CLASS_FILES) {
    const src = readRepo(rel);
    assert.match(src, /\bfwElTextClass\b/, `${rel} must wire fwElTextClass`);
    assert.doesNotMatch(src, /\bfwElClassText\b/, `${rel} must not conflate fwElClassText`);
  }
  for (const rel of PROPS_FILES) {
    const src = readRepo(rel);
    assert.match(src, /\bfw(?:Doc)?ElProps\b/, `${rel} must wire fwElProps or fwDocElProps`);
  }
});

test("dom_helpers.js adds zero extra cold-boot requests to web/index.html", async (t) => {
  const html = rawPage();
  const coldBootHtml = html.replace(/<template data-fw-runtime>[\s\S]*?<\/template>/g, "");
  assert.doesNotMatch(coldBootHtml, /dom_helpers\.js/, "dom_helpers.js must never be requested during cold boot");

  const coldExternalScripts = [];
  for (const [attrs] of scriptBlocks(coldBootHtml)) {
    const srcMatch = attrs.match(/\bsrc\s*=\s*["']([^"']+)["']/i);
    if (srcMatch) coldExternalScripts.push(srcMatch[1]);
  }
  assert.deepEqual(coldExternalScripts, ["/assets/bundles/boot-appearance.js"]);

  // Booting Now in JSDOM issues zero requests for dom_helpers.js.
  const fetched = [];
  const dom = new JSDOM(html, { runScripts: "outside-only", url: "https://orbis.test/" });
  t.after(() => dom.window.close());
  const win = dom.window;
  Object.defineProperty(win.document, "hidden", { value: false });
  win.routes = { V1_ROUTES: { getLive: "/v1/live", getStatus: "/v1/status" } };
  win.setTimeout = () => 1;
  win.fetch = async (url) => {
    fetched.push(url);
    return { ok: true, json: async () => ({ estop: { active: false }, status: { meters: {} } }) };
  };
  win.eval(bundle("boot-appearance.js").replace('import("/assets/generated/v1-routes.js")', "window.routes"));
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(win.document.querySelectorAll("script[src]").length, 1);
  assert.ok(!fetched.some((u) => String(u).includes("dom_helpers")), "zero cold-boot fetch requests to dom_helpers.js");
});
