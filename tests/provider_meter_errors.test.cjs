"use strict";
// Provider cards name the real meter error and the last good reading, and hold pacing.
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { ORBIS_PACING_MODES } = require("./pacing_modes_fixture.cjs");

const html = fs.readFileSync(path.join(__dirname, "..", "web", "index.html"), "utf8").replace(/\r\n/g, "\n");
const NOW_S = 1797300000;
const READ_AT = "2026-12-15T01:00:00Z";

function section(start, end) {
  const from = html.indexOf(start);
  assert.ok(from >= 0, `missing start marker: ${start}`);
  const to = html.indexOf(end, from + start.length);
  assert.ok(to > from, `missing end marker: ${end}`);
  return html.slice(from, to);
}

function build(meters) {
  class DateShim extends Date {
    constructor(...args) { super(...(args.length ? args : [NOW_S * 1000])); }
    static now() { return NOW_S * 1000; }
  }
  const ctx = vm.createContext({
    window: { ORBIS_PACING_MODES, __fwColabControlsInit: true, __fwColabPacingFetching: true, __fwColabPacingCache: null },
    state: { providers: [] },
    Date: DateShim,
    document: { getElementById: () => null },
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
  const data = { status: { level: "OK", meters } };
  const cards = ctx.buildLiveProviders(data);
  return { providers: data.providers, card: (id) => cards.find((c) => c.id === id) };
}

const windows = (id) => {
  const five = { pct: 12, window_min: 300, resets_at: READ_AT, resets_at_epoch: NOW_S + 3600 };
  const week = { pct: 40, window_min: 10080, resets_at: READ_AT, resets_at_epoch: NOW_S + 86400 * 4 };
  return id === "claude" ? { five_hour: five, seven_day: week } : { primary: five, secondary: week };
};
const good = (id, extra) => Object.assign({ ok: true, stale: false, as_of: READ_AT, checked_at: READ_AT }, windows(id), extra);

const ERRORS = { claude: "meter file unreadable", codex: "meter poll timed out", gemini: "cli_timeout" };
const IDS = Object.keys(ERRORS);

test("a failed meter keeps its error and last good reading on the provider and the card", () => {
  const meters = {};
  for (const id of IDS) meters[id] = { ok: false, stale: true, error: ERRORS[id], checked_at: "2026-12-15T02:00:00Z", last_ok: good(id) };
  const { providers, card } = build(meters);
  for (const id of IDS) {
    assert.equal(providers[id].error, ERRORS[id]);
    assert.equal(providers[id].last_ok, meters[id].last_ok);
    assert.equal(card(id).remainingText, `Unknown (${ERRORS[id]})`);
    assert.ok(card(id).simpleNote.endsWith(`Last good 5h 12% · 7d 40% at dt:${READ_AT}`), card(id).simpleNote);
    assert.equal(card(id).pace, "Hold");
    // The old percentages are text only, never drawn as current.
    assert.equal(card(id).win5h, null);
    assert.equal(card(id).win7d, null);
  }
});

test("a failed meter without a last good reading claims none", () => {
  const meters = {};
  for (const id of IDS) meters[id] = { ok: false, stale: true, error: ERRORS[id] };
  const { providers, card } = build(meters);
  for (const id of IDS) {
    assert.equal(providers[id].last_ok, null);
    assert.equal(card(id).remainingText, `Unknown (${ERRORS[id]})`);
    assert.doesNotMatch(card(id).simpleNote, /Last good/);
    assert.equal(card(id).pace, "Hold");
  }
});

test("a stale reading holds pacing and says since when", () => {
  const meters = {};
  for (const id of IDS) meters[id] = good(id, { stale: true });
  const { card } = build(meters);
  for (const id of IDS) {
    assert.equal(card(id).pace, "Hold");
    assert.ok(card(id).simpleNote.endsWith(`Stale since dt:${READ_AT}`), card(id).simpleNote);
  }
});

test("a reading kept through one failed poll stays live and names the failure", () => {
  const meters = { claude: good("claude") };
  for (const id of ["codex", "gemini"]) meters[id] = good(id, { last_error: { error: ERRORS[id], checked_at: READ_AT } });
  const { providers, card } = build(meters);
  for (const id of ["codex", "gemini"]) {
    assert.equal(providers[id].last_error.error, ERRORS[id]);
    assert.equal(card(id).win5h, 12);
    assert.ok(card(id).simpleNote.endsWith(`Last poll failed (${ERRORS[id]})`), card(id).simpleNote);
  }
  assert.doesNotMatch(card("claude").simpleNote, /failed|Stale|Last good/);
  for (const id of IDS) assert.equal(card(id).pace, "Auto");
});
