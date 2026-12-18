"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
require("../web/assets/schedule-compute.js");
const { editor, context } = globalThis.ScheduleCompute;

function fixture() {
  const fields = [];
  const ui = editor({
    createElement(tag) {
      const element = {
        tag, append() {}, addEventListener(event, listener) { this[event] = listener; },
        reportValidity() { return !this.required || !!this.value; },
      };
      if (["select", "input", "button"].includes(tag)) fields.push(element);
      return element;
    },
  });
  const [phase, stalls, conflict, risk, blind, author, clear] = fields;
  return { ui, phase, stalls, conflict, risk, blind, author, clear };
}

test("create a custom context including the author and all escalation flags", () => {
  const { ui, phase, stalls, conflict, risk, blind, author } = fixture();
  const body = {};
  ui.apply(body, false);
  assert.deepEqual(body, {});
  phase.value = "audit";
  phase.change();
  stalls.value = "1";
  conflict.checked = risk.checked = blind.checked = true;
  assert.equal(ui.valid(), false);
  author.value = "claude";
  assert.equal(ui.valid(), true);
  ui.apply(body, false);
  assert.deepEqual(body.compute, { phase: "audit", stall_count: 1, conflict: true,
    high_risk: true, blind_review: true, author_provider: "claude" });
});

test("unrelated changes omit compute, edits replace it and clearing sends null", () => {
  const { ui, phase, stalls, clear } = fixture();
  ui.load({ phase: "triage", stall_count: 2 });
  const patch = {};
  ui.apply(patch, true);
  assert.deepEqual(patch, {});
  phase.value = "build";
  stalls.value = "0";
  ui.apply(patch, true);
  assert.deepEqual(patch.compute, context({ phase: "build" }));
  clear.click();
  ui.apply(patch, true);
  assert.equal(patch.compute, null);
  ui.load(null);
  assert.equal(ui.read(), null);
});

test("unknown phases, authors and invalid counts are rejected", () => {
  for (const raw of [{ phase: "fast" }, { author_provider: "auto" }, { stall_count: -1 },
    { stall_count: 1.5 }, { stall_count: 2 ** 32 }]) assert.throws(() => context(raw));
});

test("all contract author providers including gemini, agy and qwen4 are accepted", () => {
  for (const author_provider of ["claude", "codex", "antigravity", "gemini", "agy", "bonsai", "qwen4"]) {
    const parsed = context({ phase: "audit", blind_review: true, author_provider });
    assert.equal(parsed.author_provider, author_provider);
    const { ui, author } = fixture();
    ui.load({ phase: "audit", blind_review: true, author_provider });
    assert.equal(author.value, author_provider);
    assert.equal(ui.read().author_provider, author_provider);
  }
});

test("load handles unknown compute values gracefully without aborting edit dialogs", () => {
  const { ui, phase, stalls, author, blind } = fixture();
  assert.doesNotThrow(() => ui.load({ phase: "triage", stall_count: 1, author_provider: "future_ai", blind_review: false }));
  assert.equal(phase.value, "triage");
  assert.equal(stalls.value, "1");
  assert.equal(author.value, "");
  assert.equal(blind.checked, false);
  const untouched = {};
  ui.apply(untouched, true);
  assert.deepEqual(untouched, {}, "untouched edit omits compute to preserve server state");

  assert.doesNotThrow(() => ui.load({ phase: "future_phase", stall_count: -5, author_provider: "future_ai" }));
  assert.equal(phase.value, "");
  assert.equal(ui.read(), null);
  const untouchedUnknownPhase = {};
  ui.apply(untouchedUnknownPhase, true);
  assert.deepEqual(untouchedUnknownPhase, {});

  assert.doesNotThrow(() => ui.load("not-an-object"));
  assert.equal(ui.read(), null);
});

test("unknown author with blind_review stays valid when untouched and requires a known author on edit", () => {
  const { ui, phase, stalls, author, blind } = fixture();
  assert.doesNotThrow(() => ui.load({ phase: "audit", stall_count: 1, blind_review: true, author_provider: "future_ai" }));
  assert.equal(phase.value, "audit");
  assert.equal(stalls.value, "1");
  assert.equal(blind.checked, true);
  assert.equal(author.value, "");
  assert.equal(ui.valid(), true, "untouched unknown author must not block unrelated schedule edits");
  const untouched = {};
  ui.apply(untouched, true);
  assert.deepEqual(untouched, {}, "untouched edit omits compute to preserve unknown server author");

  // Editing any compute field requires picking a known author while blind_review is enabled.
  stalls.value = "2";
  assert.equal(ui.valid(), false, "edited compute with blind_review requires a known author");
  author.value = "claude";
  assert.equal(ui.valid(), true);
  const edited = {};
  ui.apply(edited, true);
  assert.deepEqual(edited.compute, {
    phase: "audit",
    stall_count: 2,
    conflict: false,
    high_risk: false,
    blind_review: true,
    author_provider: "claude",
  });
});
