"use strict";
// 4-state dark-cockpit sensor envelopes, NaN chart gaps, and WAVE INHIBIT in 52-live-data.js.
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const { ORBIS_PACING_MODES } = require("./pacing_modes_fixture.cjs");

const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");

function section(start, end) {
  const from = html.indexOf(start);
  assert.ok(from >= 0, `missing start marker: ${start}`);
  const to = html.indexOf(end, from + start.length);
  assert.ok(to > from, `missing end marker: ${end}`);
  return html.slice(from, to);
}

function runDashboard(data) {
  const sensorEl = { textContent: "", dataset: {} };
  const ctx = vm.createContext({
    window: { ORBIS_PACING_MODES, __fwColabControlsInit: true, __fwColabPacingFetching: true, __fwColabPacingCache: null },
    state: { providers: [] },
    Date,
    document: { getElementById: (id) => (id === "fwSensorStatus" ? sensorEl : null) },
    fetch: async () => ({ ok: false }),
    fmtClockShort: (s) => (s ? "clk:" + s : "—"),
    fmtDateTimeShort: (s) => (s ? "dt:" + s : "—"),
    fmtDurShort: (s) => `${s}s`,
  });
  vm.runInContext(
    section("function fmtPctOrUnknown(", "function buildLiveProviders(") +
      section("function buildLiveProviders(data) {", "  function buildLiveInbox("),
    ctx
  );
  const cards = ctx.buildLiveProviders(data);
  return { cards, sensorEl, envelopes: data.sensor_envelopes };
}

test("surfaces all 4 sensor states, NaN chart gaps, and WAVE INHIBIT without fabricating 0%", () => {
  const data = {
    wave_inhibit: true,
    sensors: {
      cpu: { state: "fresh", value: 24.5, observed_at_ms: 1000, age_ms: 500, ttl_ms: 15000 },
      ram: { state: "stale", value: 68.0, observed_at_ms: 1000, age_ms: 20000, ttl_ms: 15000 },
      disk: { state: "uncertain", value: NaN, observed_at_ms: 1000, age_ms: 1000, ttl_ms: 60000 },
      gpu: { state: "unknown", value: 0, observed_at_ms: null, age_ms: null, ttl_ms: 30000 },
    },
    hardware: { ram: { used_pct: 99 }, cpu_pct: 99, disk_c: { used_pct: 99 } },
  };
  const { cards, sensorEl, envelopes } = runDashboard(data);

  assert.equal(envelopes.cpu.state, "fresh");
  assert.equal(envelopes.cpu.value, 24.5);
  assert.equal(envelopes.cpu.chartValue, 24.5);

  assert.equal(envelopes.ram.state, "stale");
  assert.equal(envelopes.ram.value, 68.0);
  assert.equal(envelopes.ram.chartValue, 68.0);

  assert.equal(envelopes.disk.state, "uncertain");
  assert.equal(envelopes.disk.value, null);
  assert.ok(Number.isNaN(envelopes.disk.chartValue));

  // Unknown must never pass a spoofed 0 through.
  assert.equal(envelopes.gpu.state, "unknown");
  assert.equal(envelopes.gpu.value, null);
  assert.ok(Number.isNaN(envelopes.gpu.chartValue));

  assert.equal(data.wave_inhibit, true);
  assert.equal(sensorEl.dataset.waveInhibit, "true");
  assert.equal(sensorEl.dataset.sensorState, "uncertain");
  assert.equal(
    sensorEl.textContent,
    "WAVE INHIBIT · CPU 24.5% FRESH · RAM 68% STALE · DISK UNCERTAIN · GPU UNKNOWN"
  );
  // T3 Code card uses cpu/disk envelopes (null disk, never 0%).
  const t3 = cards.find((c) => c.id === "t3-code");
  assert.equal(t3.win5h, 24.5);
  assert.equal(t3.win7d, null);
});

test("rejects malformed values and hostile state strings without fabricating 0%", () => {
  assert.match(html, /id="fwSensorStatus"/, "web dashboard HTML must expose real #fwSensorStatus element");
  for (const bad of [NaN, Infinity, -Infinity, -1, 100.1, "", "   ", false, true, [], [null], { toString: null }]) {
    const data = {
      sensors: {
        cpu: { state: "fresh", value: bad },
        ram: { state: "<img src=x onerror=alert(1)>", value: 42 },
      },
      hardware: { disk_c: { used_pct: bad } },
    };
    const { sensorEl, envelopes } = runDashboard(data);
    assert.equal(envelopes.cpu.state, "uncertain");
    assert.equal(envelopes.cpu.value, null);
    assert.ok(Number.isNaN(envelopes.cpu.chartValue));
    assert.equal(envelopes.disk.state, "uncertain");
    assert.equal(envelopes.disk.value, null);
    assert.ok(Number.isNaN(envelopes.disk.chartValue));
    assert.equal(envelopes.ram.state, "uncertain");
    assert.equal(envelopes.ram.value, null);
    assert.ok(Number.isNaN(envelopes.ram.chartValue));
    assert.equal(sensorEl.dataset.waveInhibit, "false");
    assert.doesNotMatch(sensorEl.textContent, /<img|WAVE INHIBIT|0%/);
  }
});

test("preserves danger styling for >100% provider usage while rejecting non-number meter coercion", () => {
  const overage = runDashboard({
    providers: {
      claude: { ok: true, session_pct: 101, weekly_pct: 101 },
      codex: { ok: true, session_pct: 101, weekly_pct: 101 },
      gemini: { ok: true, session_pct: 101, weekly_pct: 101 },
    },
    sensor_envelopes: {
      cpu: { state: "fresh", value: 31.5, observed_at_ms: 100, age_ms: 20, ttl_ms: 15000 },
    },
  });
  for (const id of ["claude", "codex", "gemini"]) {
    const card = overage.cards.find((c) => c.id === id);
    assert.equal(card.win5h, 101, `${id} win5h`);
    assert.equal(card.win7d, 101, `${id} win7d`);
    assert.equal(card.color, "danger", `${id} danger color`);
  }
  assert.equal(overage.envelopes.cpu.state, "fresh");
  assert.equal(overage.envelopes.cpu.value, 31.5);

  for (const bad of [[], [null], "   ", { toString: null }]) {
    const malformed = runDashboard({
      providers: {
        claude: { ok: true, session_pct: bad, weekly_pct: bad, session_elapsed_pct: bad },
      },
    });
    const claude = malformed.cards.find((c) => c.id === "claude");
    assert.equal(claude.win5h, null);
    assert.equal(claude.win7d, null);
  }
});

test("legacy payloads without envelopes preserve valid 0% and mark missing as unknown NaN", () => {
  const data = { hardware: { cpu_pct: 0, ram: { used_pct: null, commit_pct: "" } } };
  const { sensorEl, envelopes } = runDashboard(data);
  assert.equal(envelopes.cpu.state, "fresh");
  assert.equal(envelopes.cpu.value, 0);
  assert.equal(envelopes.cpu.chartValue, 0);
  assert.equal(envelopes.ram.state, "unknown");
  assert.equal(envelopes.ram.value, null);
  assert.ok(Number.isNaN(envelopes.ram.chartValue));
  assert.equal(envelopes.commit.state, "uncertain");
  assert.equal(envelopes.commit.value, null);
  assert.ok(Number.isNaN(envelopes.commit.chartValue));
  assert.equal(sensorEl.textContent, "CPU 0% FRESH · RAM UNKNOWN · DISK UNKNOWN · GPU UNKNOWN");
});
