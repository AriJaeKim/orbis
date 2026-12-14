import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const html = readFileSync(new URL("../web/index.html", import.meta.url), "utf8");
const start = html.indexOf("const PACING_TO_DAEMON");
const end = html.indexOf("function initProviders() {", start);
assert.ok(start > 0 && end > start, "pacing block present");
const block = html.slice(start, end);

function card(id, mode) {
  const btns = ["auto", "catch_up", "burn", "hold"].map((v) => {
    const cls = new Set(mode === v ? ["is-active"] : []);
    const attrs = { "aria-checked": String(mode === v) };
    return { dataset: { value: v }, classList: { toggle: (c, on) => (on ? cls.add(c) : cls.delete(c)), has: (c) => cls.has(c) }, setAttribute: (k, val) => { attrs[k] = val; }, attrs, cls };
  });
  const flag = { textContent: "" };
  const node = {
    dataset: { prov: id }, btns, flag,
    querySelector: (q) => (q === "[data-fwx-saved]" ? flag : null),
    querySelectorAll: () => btns,
  };
  return node;
}
const active = (c) => c.btns.filter((b) => b.cls.has("is-active")).map((b) => b.dataset.value);

function harness({ demo = false, fetchImpl, stored = {} }) {
  const writes = [];
  const adv = JSON.parse(JSON.stringify(stored));
  const cards = { anthropic: card("anthropic", "auto"), codex: card("codex", "auto") };
  const ctx = {
    FWX_DEMO: demo, adv, KEYS: { adv: "adv" }, store: { set: (k, v) => { writes.push(JSON.parse(JSON.stringify(v))); return true; } },
    PROVIDERS: [{ id: "anthropic" }, { id: "codex" }], clock: () => "12:00",
    provAdv: (id) => Object.assign({ pacing: "auto" }, adv[id] || {}),
    $: () => ({ querySelector: (q) => cards[/data-prov="(\w+)"/.exec(q)[1]] }),
    fetch: fetchImpl, document: { hidden: false }, Object, JSON, Promise, String, console,
  };
  vm.createContext(ctx);
  vm.runInContext(block + "\nthis.saveAdv = saveAdv; this.hydratePacing = hydratePacing;", ctx);
  return { ctx, writes, adv, cards };
}
const resp = (status, body) => ({ ok: status >= 200 && status < 300, status, json: async () => body });

test("a rejected pacing write is not cached locally, reverts the selector and shows the real error", async () => {
  const h = harness({ fetchImpl: async () => resp(500, { error: { code: "config_write_failed" } }) });
  const c = h.cards.anthropic;
  // The click handler already highlighted "burn" before saveAdv runs.
  c.btns.forEach((b) => { b.classList.toggle("is-active", b.dataset.value === "burn"); });
  await h.ctx.saveAdv("anthropic", { pacing: "burn" }, c);
  assert.equal(h.writes.length, 0, "nothing written to localStorage");
  assert.equal(h.adv.anthropic, undefined);
  assert.deepEqual(active(c), ["auto"], "selector back to the last confirmed mode");
  assert.match(c.flag.textContent, /config_write_failed/);
  assert.doesNotMatch(c.flag.textContent, /saved on/i);
});

test("a 2xx write is cached and reported as saved", async () => {
  const sent = [];
  const h = harness({ fetchImpl: async (url, init) => { sent.push([url, JSON.parse(init.body)]); return resp(200, {}); } });
  await h.ctx.saveAdv("anthropic", { pacing: "catch_up" }, h.cards.anthropic);
  assert.deepEqual(sent, [["/v1/providers/pacing-mode", { provider_id: "anthropic", mode: "catch_up" }]]);
  assert.equal(h.adv.anthropic.pacing, "catch_up");
  assert.equal(h.writes.length, 1);
  assert.match(h.cards.anthropic.flag.textContent, /saved to daemon/);
});

test("demo and unreachable daemon say demo only and never claim persistence", async () => {
  let calls = 0;
  const demo = harness({ demo: true, fetchImpl: async () => { calls++; return resp(200, {}); } });
  await demo.ctx.saveAdv("anthropic", { pacing: "burn" }, demo.cards.anthropic);
  assert.equal(calls, 0, "demo sends nothing");
  assert.equal(demo.writes.length, 0);
  assert.match(demo.cards.anthropic.flag.textContent, /Demo only \(not saved to daemon\)/);
  const off = harness({ fetchImpl: async () => { throw new Error("down"); } });
  await off.ctx.saveAdv("anthropic", { pacing: "hold" }, off.cards.anthropic);
  assert.equal(off.writes.length, 0);
  assert.match(off.cards.anthropic.flag.textContent, /Demo only \(not saved to daemon\)/);
  assert.doesNotMatch(off.cards.anthropic.flag.textContent, /saved to daemon \d/);
});

test("hydration applies catch_up and clears stale overrides the daemon no longer reports", async () => {
  const h = harness({
    stored: { anthropic: { pacing: "burn" }, codex: { pacing: "hold" } },
    fetchImpl: async () => resp(200, { status: { provider_pacing_modes: { anthropic: "catch_up" } } }),
  });
  h.cards.anthropic.btns.forEach((b) => b.classList.toggle("is-active", b.dataset.value === "burn"));
  h.cards.codex.btns.forEach((b) => b.classList.toggle("is-active", b.dataset.value === "hold"));
  await h.ctx.hydratePacing();
  assert.equal(h.adv.anthropic.pacing, "catch_up");
  assert.equal(h.adv.codex.pacing, "auto", "no daemon override clears the stale local one");
  assert.deepEqual(active(h.cards.anthropic), ["catch_up"]);
  assert.deepEqual(active(h.cards.codex), ["auto"]);
  // A later refresh with an external change re-hydrates; a status without the key means no overrides.
  const h2 = harness({ stored: { anthropic: { pacing: "burn" } }, fetchImpl: async () => resp(200, { status: {} }) });
  await h2.ctx.hydratePacing();
  assert.equal(h2.adv.anthropic.pacing, "auto");
});

test("hydration leaves local state alone when status cannot be read", async () => {
  const h = harness({ stored: { anthropic: { pacing: "burn" } }, fetchImpl: async () => resp(503, {}) });
  await h.ctx.hydratePacing();
  assert.equal(h.adv.anthropic.pacing, "burn");
  assert.equal(h.writes.length, 0);
});

test("every inline script block in web/index.html parses", () => {
  const scripts = [...html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)].filter(([, a]) => !/\bsrc=|type="(?!module|text\/javascript)/i.test(a));
  assert.ok(scripts.length > 0);
  for (const [, , body] of scripts) assert.doesNotThrow(() => new vm.Script(body));
});
