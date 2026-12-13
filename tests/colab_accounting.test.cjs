const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
const start = html.indexOf("  let colabAuthoritativeEpoch");
const end = html.indexOf("  function buildLiveProviders(", start);
assert.ok(start > 0 && end > start);
const window = {};
const { currentColabReading, colabProvider } = vm.runInNewContext(
  html.slice(start, end) + "\n({ currentColabReading, colabProvider })", { window }
);

test("unknown accounting holds and leaves both bars empty", () => {
  const card = colabProvider({ ok: false, available_cu: 125, used_pct: null });
  assert.equal(card.pace, "Hold");
  assert.equal(card.unknown, true);
  assert.equal(card.win5h, null);
  assert.equal(card.win7d, null);
  assert.match(card.remainingText, /Bank unknown CU .* Available 125 CU .* Spent unknown CU .* Reservations unknown CU/);
  assert.doesNotMatch(card.resetText, /\b0\b/);
});

test("zero monthly use does not manufacture missing daily readings or reservations", () => {
  const card = colabProvider({ ok: true, used_pct: 0, used_cu: 0, daily_used_pct: null,
    banked_cu: 90, available_cu: 120, remaining_cu: 90, committed_cu: null });
  assert.equal(card.win7d, 0);
  assert.equal(card.win5h, null);
  assert.equal(card.expected5h, null);
  assert.match(card.remainingText, /Bank 90 CU .* Available 120 CU .* Spent 0 CU .* Reservations unknown CU/);
  assert.match(card.resetText, /Today unknown CU .* Target unknown CU\/day .* unknown/);
});

test("overage stays visible and a blocked under-pace report holds", () => {
  const card = colabProvider({ ok: true, used_pct: 8, daily_used_pct: 200, daily_used_cu: 20,
    committed_cu: 0, pace_level: "under_pace", dispatch_recommended: false });
  assert.equal(card.win5h, 200);
  assert.match(card.resetText, /Today 20 CU/);
  assert.match(card.remainingText, /Reservations 0 CU/);
  assert.equal(card.pace, "Hold");
});

test("zero headroom overrides steady and reduced pacing", () => {
  for (const [pace_level, pace] of [["on_pace", "Auto"], ["over_pace", "Step Down"]]) {
    const reading = { ok: true, used_pct: 50, pace_level, dispatch_recommended: false };
    assert.equal(colabProvider({ ...reading, available_headroom_cu: 0 }).pace, "Hold");
    assert.equal(colabProvider({ ...reading, available_headroom_cu: 1 }).pace, pace);
  }
});

test("live unavailable replaces cached success without mixing sources", () => {
  const cached = { ok: true, used_pct: 40 };
  window.__fwColabPacingCache = cached;
  window.__fwColabPacingAt = Date.now();
  assert.equal(currentColabReading({}), cached);
  const hold = { ok: false };
  assert.equal(currentColabReading({ providers: { colab: hold } }), hold);
  assert.equal(currentColabReading({ colab: hold }), hold);
  assert.equal(currentColabReading({}), null);
  window.__fwColabPacingCache = cached;
  window.__fwColabPacingAt = Date.now() - 26000;
  assert.equal(currentColabReading({}), null);
});

test("rendered daily labels distinguish missing, zero and twice target", () => {
  const a = html.indexOf("    const simpleList = state.providers.filter");
  const b = html.indexOf("    if (typeof window.__fwBindColabControls", a);
  assert.ok(a > 0 && b > a);
  const script = new vm.Script(html.slice(html.indexOf("  function fmtPctOrUnknown("), start) + html.slice(a, b));
  for (const [value, label] of [[null, "Unknown"], [0, "0% used"], [200, "200% used"]]) {
    const provider = colabProvider({ ok: true, used_pct: 0, daily_used_pct: value });
    let markup;
    script.runInNewContext({
      state: { mode: "default", providers: [provider] },
      window: {}, document: { createElement: () => ({}) }, escapeHtml: String,
      simpleMount: { appendChild: card => { markup = card.innerHTML; } }
    });
    assert.ok(markup.includes('class="meter-nums">' + label + '</span>'));
    if (value === 0) assert.equal(markup.match(/width:0%/g)?.length, 2);
    assert.ok(markup.includes("Reservations unknown CU"));
  }
});

test("deferred hydration clears cached success before returning", () => {
  const a = html.indexOf("  function hydrateFromLive(");
  const b = html.indexOf("    try { if (window.fwUx5", a);
  assert.ok(a > 0 && b > a);
  const hydrate = vm.runInNewContext(html.slice(a, b) + "} hydrateFromLive", {
    window, currentColabReading, hydrateDelegatePreference() {}, renderFallbackModels() {},
    shouldSkipBackgroundHydrate: () => true, updateLiveHeaderStatus() {}
  });
  const catchUp = { ok: true, used_pct: 8, pace_level: "under_pace",
    available_headroom_cu: 10, dispatch_recommended: true };
  window.__fwColabPacingCache = catchUp;
  window.__fwColabPacingAt = Date.now();
  assert.equal(colabProvider(currentColabReading({})).pace, "Catch Up");
  hydrate({ colab: { ...catchUp, available_headroom_cu: 0, dispatch_recommended: false } });
  hydrate({});
  assert.equal(colabProvider(currentColabReading({})).pace, "Hold");
  hydrate({ colab: { ok: false } });
  assert.equal(currentColabReading({}), null);
});

test("late fallback cannot replace a deferred live Hold after an empty update", async () => {
  const a = html.indexOf("  function hydrateFromLive(");
  const b = html.indexOf("    try { if (window.fwUx5", a);
  const c = html.indexOf("    const colabReading = currentColabReading(data);", end);
  const d = html.indexOf("      if (!window.__fwColabControlsInit)", c);
  assert.ok(a > 0 && b > a && c > end && d > c);
  const window = {};
  let resolve;
  const pending = new Promise(done => { resolve = done; });
  const hydrate = vm.runInNewContext(html.slice(start, end) + html.slice(a, b) +
    "} function launch(data) {" + html.slice(c, d) + "} launch({}); hydrateFromLive", {
    window, fetch: () => pending, hydrateDelegatePreference() {}, renderFallbackModels() {},
    shouldSkipBackgroundHydrate: () => true, updateLiveHeaderStatus() {}
  });
  assert.equal(window.__fwColabPacingFetching, true);
  const catchUp = { ok: true, used_pct: 8, pace_level: "under_pace",
    available_headroom_cu: 10, dispatch_recommended: true };
  const hold = { ...catchUp, available_headroom_cu: 0, dispatch_recommended: false };
  hydrate({ providers: { colab: hold } });
  hydrate({});
  assert.equal(window.__fwColabPacingCache, hold);
  resolve({ ok: true, json: async () => catchUp });
  await new Promise(setImmediate);
  assert.equal(window.__fwColabPacingFetching, false);
  assert.equal(colabProvider(window.__fwColabPacingCache).pace, "Hold");
});
