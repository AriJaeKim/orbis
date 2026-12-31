import pacingFixture from "./pacing_modes_fixture.cjs";
import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";
import { dashboardPage } from "./support/web_page.cjs";

const html = dashboardPage();
const { ORBIS_PACING_MODES } = pacingFixture;
const MODES = Array.from(ORBIS_PACING_MODES, (m) => m.wire);
const start = html.indexOf("const PACING_TO_DAEMON");
const end = html.indexOf("function initProviders() {", start);
assert.ok(start > 0 && end > start, "pacing block present");
const block = html.slice(start, end);

function card(id, mode) {
  const btns = MODES.filter((m) => m !== "normal").map((v) => {
    const cls = new Set(mode === v ? ["is-active"] : []);
    const attrs = { "aria-checked": String(mode === v) };
    return { dataset: { value: v }, classList: { toggle: (c, on) => (on ? cls.add(c) : cls.delete(c)), contains: (c) => cls.has(c) },
      getAttribute: k => attrs[k], setAttribute: (k, val) => { attrs[k] = val; }, attrs, cls };
  });
  const flag = { textContent: "" }, unknown = { textContent: "" };
  const node = {
    dataset: { prov: id }, btns, flag, unknown,
    querySelector: (q) => (q === "[data-fwx-saved]" ? flag : q === "[data-fwx-unknown-pacing]" ? unknown : null),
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
    window: { ORBIS_PACING_MODES }, FWX_DEMO: demo, adv, KEYS: { adv: "adv" }, store: { set: (k, v) => { writes.push(JSON.parse(JSON.stringify(v))); return true; } },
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

for (const mode of MODES.filter((m) => m !== "auto" && m !== "normal")) test(`${mode} persists for one provider, survives hydration and can be cleared`, async () => {
  let saved;
  const h = harness({ fetchImpl: async (url, init) => {
    if (init.method === "POST") {
      assert.equal(url, "/v1/providers/pacing-mode");
      saved = JSON.parse(init.body);
    }
    return resp(200, { status: { provider_pacing_modes: { anthropic: saved.mode } } });
  } });
  await h.ctx.saveAdv("anthropic", { pacing: mode }, h.cards.anthropic);
  assert.deepEqual(saved, { provider_id: "anthropic", mode: mode });
  await h.ctx.hydratePacing();
  assert.deepEqual(active(h.cards.anthropic), [mode]);
  assert.deepEqual(active(h.cards.codex), ["auto"]);
  await h.ctx.saveAdv("anthropic", { pacing: "auto" }, h.cards.anthropic);
  assert.equal(saved.mode, "normal");
  await h.ctx.hydratePacing();
  assert.deepEqual(active(h.cards.anthropic), ["auto"]);
});

test("a mode this page does not know shows its raw name instead of Auto", async () => {
  const h = harness({ fetchImpl: async () => resp(200, { status: { provider_pacing_modes: { anthropic: "future_mode" } } }) });
  await h.ctx.hydratePacing();
  assert.deepEqual(active(h.cards.anthropic), []);
  assert.equal(h.cards.anthropic.unknown.textContent, "Saved mode: future_mode");
  assert.equal(h.cards.codex.unknown.textContent, "");
});

test("every pacing surface lists the generated modes and keeps no list of its own", () => {
  assert.ok(MODES.includes("never_hold_auto"));
  assert.doesNotMatch(html, /never_hold/, "modes come only from generated/pacing-modes.js");
  assert.doesNotMatch(html, /Never hold/);
  const load = html.indexOf('src="assets/generated/pacing-modes.js"');
  assert.ok(load > 0 && load < html.indexOf("window.ORBIS_PACING_MODES"), "the list loads before its first reader");
  const line = (text) => { const at = html.indexOf(text); assert.ok(at > 0, text); return html.slice(at, html.indexOf("\n", at)); };
  const run = (source, name) => vm.runInNewContext(source + ";" + name, { window: { ORBIS_PACING_MODES } });
  const others = MODES.filter((m) => m !== "normal");
  const label = Object.fromEntries(Array.from(ORBIS_PACING_MODES, (m) => [m.wire, m.label]));
  assert.deepEqual([...run(line("const PACE_MODES ="), "PACE_MODES")], others.map((m) => label[m]));
  assert.deepEqual(Array.from(run(line("const PACING = "), "PACING"), (m) => m.wire), others);
  assert.deepEqual({ ...run(line("const paceOverrideLabel ="), "paceOverrideLabel") }, label);
  const tour = run("const CFG = {" + line("pacingModes: window.") + "}", "CFG").pacingModes;
  assert.deepEqual(Array.from(tour, (m) => m[0]), MODES);
  assert.ok(Array.from(tour).every(([wire, text]) => text.startsWith(label[wire])));
  assert.deepEqual(Array.from(run(line("var PACING_MODES ="), "PACING_MODES"), (m) => [...m]), MODES.map((m) => [m, label[m]]));
});

test("the overview keeps old saved names, sends the wire mode and posts auto as auto", () => {
  const names = html.slice(html.indexOf("const PACE_MODES ="), html.indexOf("const BUILTIN_COMPOSER_PROVIDERS"));
  const ctx = vm.createContext({ window: { ORBIS_PACING_MODES } });
  vm.runInContext(names + ";this.paceName = paceName;", ctx);
  assert.deepEqual(["Catch Up", "Catch-Up", "Step Down", "Never hold (auto)", undefined].map(ctx.paceName),
    ["Catch-up", "Catch-up", "Slow", "Never hold (auto)", "Auto"]);
  const at = html.indexOf("const apiMode =");
  const send = html.slice(at, html.indexOf("\n", at));
  for (const { wire, label } of ORBIS_PACING_MODES)
    assert.equal(vm.runInNewContext(send + "apiMode", { window: { ORBIS_PACING_MODES }, nextPace: label }), wire);
});

test("the refill line shows burn streams and says unknown instead of zero", () => {
  const from = html.indexOf('const refillStatus = document.getElementById("fwxRefillStatus")');
  const block = html.slice(from, html.indexOf("// Apply explicit persisted provider_pacing overrides", from));
  const show = (summary) => {
    const el = { textContent: "" };
    vm.runInNewContext(block, { document: { getElementById: () => el }, Number, data: { slot_refill: { summary: { enabled: true, ...summary } } } });
    return el.textContent;
  };
  assert.match(show({ burn_active: true, effective_slots: 3, burn_mode_floor: 2 }), / \| burn: 3 parallel \(floor 2\)$/);
  assert.match(show({ burn_active: true, effective_slots: null, burn_mode_floor: 2 }), /burn: unknown parallel \(floor 2\)$/);
  for (const burn_active of [false, null, undefined]) assert.doesNotMatch(show({ burn_active, burn_mode_floor: 2 }), /burn/);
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

test("offline Hold reverts the selector at once and a reconnect hydrate keeps the confirmed Auto", async () => {
  let up = false;
  const h = harness({ fetchImpl: async (url) => { if (!up) throw new Error("down"); return resp(200, { status: { provider_pacing_modes: {} } }); } });
  const c = h.cards.anthropic;
  c.btns.forEach((b) => b.classList.toggle("is-active", b.dataset.value === "hold"));
  await h.ctx.saveAdv("anthropic", { pacing: "hold" }, c);
  assert.deepEqual(active(c), ["auto"], "reverted immediately, not left on Hold");
  assert.match(c.flag.textContent, /Demo only/);
  // Even if something re-highlighted Hold, a reconnect hydrate (daemon says Auto, cache already Auto) fixes the selector.
  c.btns.forEach((b) => b.classList.toggle("is-active", b.dataset.value === "hold"));
  up = true;
  await h.ctx.hydratePacing();
  assert.deepEqual(active(c), ["auto"]);
  assert.equal(h.adv.anthropic, undefined, "Hold was never cached");
});

test("a hydrate that started before a Hold save cannot overwrite the saved Hold with stale Burn", async () => {
  const gates = [];
  const defer = () => new Promise((r) => gates.push(r));
  const h = harness({
    fetchImpl: async (url) => {
      await defer();
      return url === "/v1/status" ? resp(200, { status: { provider_pacing_modes: { anthropic: "burn" } } }) : resp(200, {});
    },
  });
  const c = h.cards.anthropic;
  const hydrating = h.ctx.hydratePacing();              // gates[0]: stale status read (Burn)
  c.btns.forEach((b) => b.classList.toggle("is-active", b.dataset.value === "hold"));
  const saving = h.ctx.saveAdv("anthropic", { pacing: "hold" }, c); // gates[1]: POST
  gates[1](); await saving;
  gates[0](); await hydrating;                           // stale hydrate lands after the save
  assert.equal(h.adv.anthropic.pacing, "hold");
  assert.deepEqual(active(c), ["hold"], "selector still shows the confirmed Hold");
  assert.match(c.flag.textContent, /saved to daemon/);
  // A hydrate that begins while a save is in flight is skipped outright.
  let calls = 0;
  const h2 = harness({ fetchImpl: async () => { calls++; await defer(); return resp(200, {}); } });
  const save2 = h2.ctx.saveAdv("anthropic", { pacing: "hold" }, h2.cards.anthropic);
  await h2.ctx.hydratePacing();
  assert.equal(calls, 1, "only the POST went out");
  gates[gates.length - 1](); await save2;
  assert.equal(h2.adv.anthropic.pacing, "hold");
});

test("overlapping saves: a failing Burn after a confirmed Hold reverts to Hold, not the stale Auto", async () => {
  const gates = {};
  const h = harness({
    fetchImpl: async (url, init) => {
      const mode = JSON.parse(init.body).mode;
      await new Promise((r) => { gates[mode] = r; });
      return mode === "burn" ? resp(500, { error: { code: "config_write_failed" } }) : resp(200, {});
    },
  });
  const c = h.cards.anthropic;
  c.btns.forEach((b) => b.classList.toggle("is-active", b.dataset.value === "hold"));
  const holdSave = h.ctx.saveAdv("anthropic", { pacing: "hold" }, c);
  c.btns.forEach((b) => b.classList.toggle("is-active", b.dataset.value === "burn"));
  const burnSave = h.ctx.saveAdv("anthropic", { pacing: "burn" }, c);
  gates.hold(); await holdSave;
  assert.equal(h.adv.anthropic.pacing, "hold");
  assert.deepEqual(active(c), ["burn"], "older response does not touch the newer pending click");
  gates.burn(); await burnSave;
  assert.equal(h.adv.anthropic.pacing, "hold", "confirmed cache is Hold");
  assert.deepEqual(active(c), ["hold"], "selector shows latest confirmed Hold, not stale Auto");
  assert.match(c.flag.textContent, /config_write_failed/);
});

test("overlapping saves: an older response landing after a newer confirmed save cannot clobber it", async () => {
  const gates = {};
  const h = harness({ fetchImpl: async (url, init) => { const m = JSON.parse(init.body).mode; await new Promise((r) => { gates[m] = r; }); return resp(200, {}); } });
  const c = h.cards.anthropic;
  const holdSave = h.ctx.saveAdv("anthropic", { pacing: "hold" }, c);
  const burnSave = h.ctx.saveAdv("anthropic", { pacing: "burn" }, c);
  gates.burn(); await burnSave;
  gates.hold(); await holdSave;
  assert.equal(h.adv.anthropic.pacing, "burn");
  assert.deepEqual(active(c), ["burn"]);
});

test("overlapping saves: Burn failing before an older Hold succeeds leaves cache and selector on Hold", async () => {
  const gates = {};
  const h = harness({
    fetchImpl: async (url, init) => {
      const mode = JSON.parse(init.body).mode;
      await new Promise((r) => { gates[mode] = r; });
      return mode === "burn" ? resp(500, { error: { code: "config_write_failed" } }) : resp(200, {});
    },
  });
  const c = h.cards.anthropic;
  c.btns.forEach((b) => b.classList.toggle("is-active", b.dataset.value === "hold"));
  const holdSave = h.ctx.saveAdv("anthropic", { pacing: "hold" }, c);
  c.btns.forEach((b) => b.classList.toggle("is-active", b.dataset.value === "burn"));
  const burnSave = h.ctx.saveAdv("anthropic", { pacing: "burn" }, c);
  gates.burn(); await burnSave;
  assert.deepEqual(active(c), ["burn"], "Hold still pending: the newer click is untouched");
  assert.match(c.flag.textContent, /config_write_failed/);
  gates.hold(); await holdSave;
  assert.equal(h.adv.anthropic.pacing, "hold", "late Hold 200 is cached");
  assert.deepEqual(active(c), ["hold"], "selector reconciles to the confirmed Hold, not Auto");
  assert.match(c.flag.textContent, /config_write_failed/, "older success never clobbers the newest save's status");
  assert.doesNotMatch(c.flag.textContent, /saved to daemon/);
});

test("provider stream max aligns with desktop MAX_PARALLEL_STREAMS and preserves persisted values on read", async () => {
  const desktopModel = readFileSync(
    new URL("../desktop/src/components/provider-pacing/providerPacingModel.ts", import.meta.url),
    "utf8",
  );
  const desktopMaxMatch = desktopModel.match(/export const MAX_PARALLEL_STREAMS\s*=\s*(\d+)/);
  assert.ok(desktopMaxMatch, "desktop MAX_PARALLEL_STREAMS constant present");
  const desktopMax = Number(desktopMaxMatch[1]);

  const daemon = readFileSync(new URL("../rust/crates/fw-daemon/src/toggles.rs", import.meta.url), "utf8");
  const daemonMax = Number(daemon.match(/pub const MAX_PARALLEL_STREAMS: u64 = (\d+);/)?.[1]);
  assert.equal(desktopMax, daemonMax, "desktop stream cap matches daemon");
  const webLimits = Array.from(html.matchAll(/(?:var|const) MAX_PARALLEL_STREAMS\s*=\s*(\d+);/g), m => Number(m[1]));
  assert.deepEqual(webLimits, [daemonMax, daemonMax], "both web editors match daemon");
  assert.match(
    html,
    /max="' \+ MAX_PARALLEL_STREAMS \+ '" step="1" inputmode="numeric"/,
    "renderAdv uses named MAX_PARALLEL_STREAMS constant",
  );

  // hydrateProviderStreams preserves existing persisted values > MAX_PARALLEL_STREAMS without clamping.
  const inputs = {
    anthropic: { value: "", dataset: {} },
    codex: { value: "", dataset: {} },
  };
  const adv = {};
  const ctx = {
    FWX_DEMO: false,
    adv,
    KEYS: { adv: "adv" },
    store: { set: () => true },
    PROVIDERS: [{ id: "anthropic" }, { id: "codex" }],
    clock: () => "12:00",
    provAdv: (id) => Object.assign({ pacing: "auto", streams: "unlimited" }, adv[id] || {}),
    $: () => ({
      querySelector: (q) => {
        const m = /data-prov="(\w+)"/.exec(q);
        return m ? inputs[m[1]] : null;
      },
    }),
    window: {
      ORBIS_PACING_MODES,
      fwUxW2: {
        serverToggles: async () => ({
          provider_granularity: {
            anthropic: { stream_limit: desktopMax + 64 },
            codex: { stream_limit: null },
          },
        }),
      },
    },
    document: { hidden: false, activeElement: null },
    fetch: async () => resp(200, {}),
    Number,
    Object,
    JSON,
    Promise,
    String,
    console,
  };
  vm.createContext(ctx);
  vm.runInContext(block + "\nthis.hydrateProviderStreams = hydrateProviderStreams;", ctx);
  await ctx.hydrateProviderStreams();
  assert.equal(adv.anthropic.streams, desktopMax + 64, "persisted value above max is preserved on read");
  assert.equal(inputs.anthropic.value, String(desktopMax + 64));
  assert.equal(adv.codex.streams, "unlimited");
  assert.equal(inputs.codex.value, "");

  // coercePacing preserves persisted max_streams > MAX_PARALLEL_STREAMS on read, while validatePacing rejects edits > max.
  const pStart = html.indexOf("var PACING_PROVIDERS");
  const pEnd = html.indexOf("function mountProviderPacing(", pStart);
  assert.ok(pStart > 0 && pEnd > pStart, "pacing coercion block present");
  const pCtx = {
    window: { ORBIS_PACING_MODES },
    isObj: (v) => !!v && typeof v === "object" && !Array.isArray(v),
    Number,
    Math,
    isFinite,
  };
  vm.createContext(pCtx);
  vm.runInContext(html.slice(pStart, pEnd) + "\nthis.coercePacing = coercePacing; this.validatePacing = validatePacing; this.MAX_PARALLEL_STREAMS = MAX_PARALLEL_STREAMS;", pCtx);
  assert.equal(pCtx.MAX_PARALLEL_STREAMS, desktopMax);
  for (const mode of [...MODES, "future_mode"]) assert.equal(pCtx.coercePacing({ mode }).mode, mode);
  assert.equal(pCtx.coercePacing({}).mode, "auto");
  assert.equal(pCtx.coercePacing({ max_streams: desktopMax + 32 }).max_streams, desktopMax + 32);
  assert.ok(pCtx.validatePacing({ reserve_5h_pct: 90, hard_cap_pct: 99, max_streams: desktopMax + 1 }).length > 0);
  assert.equal(pCtx.validatePacing({ reserve_5h_pct: 90, hard_cap_pct: 99, max_streams: desktopMax }).length, 0);
});

test("layout collision guards: orbGuideTipChip sits outside .orb-app and mobile corner tools hide when right drawer opens", () => {
  const secStart = html.indexOf('id="tab-constellation"');
  const tipIdx = html.indexOf('id="orbGuideTipChip"', secStart);
  const orbAppIdx = html.indexOf('<div class="orb-app">', secStart);
  assert.ok(secStart > 0 && tipIdx > secStart && orbAppIdx > tipIdx, "#orbGuideTipChip must sit before .orb-app so 2D grid never overlaps #orbitPromptInput");

  const gemCss = readFileSync(new URL("../web/assets/styles/gemini-design-system-b.css", import.meta.url), "utf8");
  assert.match(gemCss, /\.fw-mob-guide-wrap \.fw-guide-dismiss-x\s*\{[^}]*left:\s*-6px;[^}]*right:\s*auto;/);

  const polishCss = readFileSync(new URL("../web/assets/styles/polish-batch-10items.css", import.meta.url), "utf8");
  assert.match(polishCss, /body\.fw-right-drawer-open\s+#fwMobileCornerTools/);
  assert.match(polishCss, /body\.fw-right-drawer-open\s+\.fw-mobile-corner-tools/);
});

test("unchanged status pacing does not touch selector classes or attributes", async () => {
  const h = harness({ fetchImpl: async () => resp(200, { status: { provider_pacing_modes: { codex: "hold" } } }) });
  await h.ctx.hydratePacing();
  assert.deepEqual(active(h.cards.codex), ["hold"]);
  let writes = 0;
  for (const c of Object.values(h.cards)) for (const b of c.btns) {
    b.classList.toggle = b.setAttribute = () => { writes++; };
  }
  await h.ctx.hydratePacing();
  assert.equal(writes, 0);
});
