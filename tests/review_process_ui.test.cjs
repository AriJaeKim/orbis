"use strict";
// FW Review Process Settings panel (web/index.html #fwReviewProcessScript):
// on/off toggle, per-scope overrides, built-in profile editing/reset and
// custom profile create/delete against an in-memory /v1/review-process fake.
const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const html = readFileSync(path.join(__dirname, "..", "web", "index.html"), "utf8");
const OPEN = '<script id="fwReviewProcessScript">';
const start = html.indexOf(OPEN);
const source = html.slice(start + OPEN.length, html.indexOf("</script>", start));
const SEED_ID = "three-model-blind";
const LIMITS = {
  efforts: ["low", "medium", "high", "xhigh", "max"],
  known_scopes: ["plan", "pr_low_risk", "pr_high_risk", "release"],
  max_weight: 10, max_reviewers: 16, max_profiles: 32, max_scopes: 16
};
const reviewer = (id, model, provider, weight) =>
  ({ id, label: id, provider, model, effort: "high", weight, enabled: true });
const seed = () => ({
  id: SEED_ID, name: "3-Model Blind Review", enabled: true, blind_mode: true,
  quorum_required: 2, scopes: [...LIMITS.known_scopes], built_in: true,
  reviewers: [reviewer("astra", "gpt-6.3-astra", "codex", 1.5),
    reviewer("neon", "gemini-4-neon", "antigravity", 1.0),
    reviewer("opus", "claude-opus-5-5", "claude", 0.75)]
});

function element(tag) {
  return {
    tagName: tag, children: [], attrs: {},
    append(...c) { this.children.push(...c); },
    replaceChildren(...c) { this.children = c; },
    setAttribute(k, v) { this.attrs[k] = v; }, focus() {}
  };
}
function find(node, pred) {
  if (pred(node)) return node;
  for (const child of node.children || []) {
    const hit = find(child, pred);
    if (hit) return hit;
  }
  return null;
}
const byText = (root, text) => find(root, n => n.textContent === text);

function mount({ host = "127.0.0.1", fail } = {}) {
  const ids = [...html.matchAll(/id="(rp[A-Z]\w*|reviewProcessPanel)"/g)].map(m => m[1]);
  const ui = Object.fromEntries(ids.map(id => [id, element("x")]));
  const calls = [];
  const doc = {
    schema_version: 1, revision: 0, enabled: false, default_profile: SEED_ID,
    scope_overrides: {}, profiles: [seed()], limits: LIMITS,
    storage: { file: "review-process.json", persisted: false }
  };
  const resolve = () => {
    doc.resolved = Object.fromEntries(LIMITS.known_scopes.map(s => [s, doc.enabled
      ? { enabled: true, profile_id: SEED_ID, reason: "scope_match" }
      : { enabled: false, profile_id: null, reason: "review_process_disabled" }]));
  };
  resolve();
  const reply = (status, body) => ({ ok: status < 400, status, json: async () => JSON.parse(JSON.stringify(body)) });
  async function fetch(url, options) {
    const body = options.body ? JSON.parse(options.body) : undefined;
    calls.push([url, options.method, body]);
    assert.equal(options.headers.Authorization, "Bearer fixture");
    assert.equal(options.redirect, "error");
    if (fail) return reply(fail.status, { error: fail.error });
    const id = decodeURIComponent(url.split("/profiles/")[1] || "");
    if (options.method === "PUT" && url === "/v1/review-process") Object.assign(doc, body);
    if (options.method === "POST") {
      if (doc.profiles.some(p => p.id === body.id)) return reply(409, { error: { code: "review_profile_id_taken" } });
      doc.profiles.push({ ...body, built_in: false });
    }
    if (options.method === "PUT" && id) doc.profiles = doc.profiles.map(p => p.id === id ? body : p);
    if (options.method === "DELETE") {
      doc.profiles = id === SEED_ID ? doc.profiles.map(p => p.id === id ? seed() : p)
        : doc.profiles.filter(p => p.id !== id);
    }
    if (options.method !== "GET") { doc.revision += 1; doc.storage.persisted = true; }
    resolve();
    return reply(200, doc);
  }
  const window = {};
  vm.runInNewContext(source, {
    window, location: { hostname: host }, document: { createElement: element },
    fetch, confirm: () => true, JSON, Number, Object, Set, String, encodeURIComponent
  });
  const api = window.fwReviewProcess.setup({
    headers: () => ({ "Content-Type": "application/json", Authorization: "Bearer fixture" }),
    byId: id => ui[id], host
  });
  return { ui, calls, doc, api, window };
}

test("hook passes the private header builder without exposing it globally", () => {
  assert.ok(start > 0 && start < html.indexOf('<script>\r\n(function () {\r\n  "use strict";\r\n\r\n  const PACE_MODES'),
    "script must load before the Settings IIFE that calls setup()");
  assert.match(html, /^ {2}window\.fwReviewProcess\?\.setup\(\{ headers: harnessHeaders \}\);\r?$/m);
  assert.doesNotMatch(source, /window\.(harnessHeaders|harnessBearer)/);
  assert.ok(source.split("\n").length <= 500, "module stays under 500 lines");
  const { window } = mount();
  assert.ok(Object.isFrozen(window.fwReviewProcess));
  assert.deepEqual(Object.keys(window), ["fwReviewProcess"]);
});

test("load, global on/off toggle and per-scope overrides use PUT /v1/review-process", async () => {
  const { ui, calls } = mount();
  await ui.rpLoad.onclick();
  assert.equal(ui.rpEnabled.checked, false);
  assert.equal(ui.rpEnabled.disabled, false);
  assert.equal(ui.rpScopes.children.length, LIMITS.known_scopes.length);
  assert.match(ui.rpJson.textContent, /"gpt-6.3-astra"/);
  ui.rpEnabled.checked = true;
  await ui.rpEnabled.onchange();
  assert.deepEqual(calls[1], ["/v1/review-process", "PUT",
    { enabled: true, default_profile: SEED_ID, scope_overrides: {} }]);
  assert.equal(ui.rpEnabled.attrs["aria-checked"], "true");
  assert.equal(ui.rpStatus.textContent, "Saved (revision 1).");
  const lowRisk = find(ui.rpScopes, n => n.ariaLabel === "Override for pr_low_risk");
  lowRisk.value = "__off__";
  await lowRisk.onchange();
  assert.deepEqual(calls[2][2].scope_overrides, { pr_low_risk: { enabled: false } });
  const release = find(ui.rpScopes, n => n.ariaLabel === "Override for release");
  release.value = SEED_ID;
  await release.onchange();
  assert.deepEqual(calls[3][2].scope_overrides,
    { pr_low_risk: { enabled: false }, release: { enabled: true, profile_id: SEED_ID } });
  const plain = find(ui.rpScopes, n => n.ariaLabel === "Override for pr_low_risk");
  plain.value = "";
  await plain.onchange();
  assert.deepEqual(calls[4][2].scope_overrides, { release: { enabled: true, profile_id: SEED_ID } });
});

test("built-in profile is editable inline and can be reset", async () => {
  const { ui, calls } = mount();
  await ui.rpLoad.onclick();
  ui.rpProfile.value = SEED_ID;
  ui.rpProfile.onchange();
  assert.equal(ui.rpEditor.hidden, false);
  const opus = find(ui.rpEditor, n => n.value === "claude-opus-5-5");
  opus.value = "claude-opus-5-6";
  opus.oninput();
  const weights = [];
  find(ui.rpEditor, n => { if (n.ariaLabel === "Weight") weights.push(n); return false; });
  assert.equal(weights.length, 3);
  assert.equal(weights[2].max, String(LIMITS.max_weight));
  weights[2].value = "2";
  weights[2].oninput();
  assert.ok(byText(ui.rpEditor, "Quorum 2 of 3 enabled reviewers; enabled weight total 4.5."));
  const id = find(ui.rpEditor, n => n.value === SEED_ID);
  assert.equal(id.readOnly, true);
  await byText(ui.rpEditor, "Save profile").onclick();
  assert.equal(calls[1][0], "/v1/review-process/profiles/" + SEED_ID);
  assert.equal(calls[1][1], "PUT");
  assert.equal(calls[1][2].reviewers[2].weight, 2);
  assert.equal(calls[1][2].reviewers[2].model, "claude-opus-5-6");
  assert.equal(ui.rpEditor.hidden, false, "selection survives the save");
  await byText(ui.rpEditor, "Reset to built-in").onclick();
  assert.deepEqual(calls[2].slice(0, 2), ["/v1/review-process/profiles/" + SEED_ID, "DELETE"]);
  assert.ok(find(ui.rpEditor, n => n.ariaLabel === "Model" && n.value === "claude-opus-5-5"));
});

test("custom profiles can be created, conflict-checked and deleted", async () => {
  const { ui, calls, doc } = mount();
  await ui.rpLoad.onclick();
  ui.rpNew.onclick();
  assert.equal(byText(ui.rpEditor, "New custom profile") !== null, true);
  const idInput = find(ui.rpEditor, n => n.value === "custom-profile");
  assert.equal(idInput.readOnly, false);
  idInput.value = SEED_ID;
  idInput.oninput();
  await byText(ui.rpEditor, "Save profile").onclick();
  assert.equal(ui.rpStatus.textContent, "review_profile_id_taken");
  assert.equal(ui.rpEditor.hidden, false, "draft kept after a conflict");
  idInput.value = "solo";
  idInput.oninput();
  await byText(ui.rpEditor, "+ Reviewer").onclick();
  assert.equal(find(ui.rpEditor, n => n.value === "reviewer-4") !== null, true);
  await byText(ui.rpEditor, "Save profile").onclick();
  assert.deepEqual(calls[2].slice(0, 2), ["/v1/review-process/profiles", "POST"]);
  assert.equal(calls[2][2].built_in, false);
  assert.equal(calls[2][2].reviewers.length, 4);
  assert.equal(doc.profiles.length, 2);
  await byText(ui.rpEditor, "Delete profile").onclick();
  assert.deepEqual(calls[3].slice(0, 2), ["/v1/review-process/profiles/solo", "DELETE"]);
  assert.equal(ui.rpEditor.hidden, true);
});

test("server validation codes and fields are shown verbatim", async () => {
  const { ui } = mount({ fail: { status: 400, error: { code: "invalid_review_profile", field: "quorum_required" } } });
  await ui.rpLoad.onclick();
  assert.equal(ui.rpStatus.textContent, "invalid_review_profile: quorum_required");
  const unauth = mount({ fail: { status: 401, error: { code: "unauthorized" } } });
  await unauth.ui.rpLoad.onclick();
  assert.match(unauth.ui.rpStatus.textContent, /private daemon bearer/);
});

test("remote pages cannot manage the review process", () => {
  const { ui, calls, api } = mount({ host: "example.org" });
  assert.equal(api, null);
  assert.equal(ui.rpLoad.disabled, true);
  assert.equal(calls.length, 0);
});
