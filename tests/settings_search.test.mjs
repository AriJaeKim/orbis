import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const html = readFileSync(new URL("../web/index.html", import.meta.url), "utf8");
const at = needle => {
  const i = html.indexOf(needle);
  assert.notEqual(i, -1, `missing ${needle}`);
  return i;
};

test("Hook Timers & Custom Scripts live in Engine, not Providers", () => {
  const providers = at('id="settingsPageProviders"');
  const orbit = at('id="settingsPageOrbit"');
  const engine = at('id="settingsPageEngine"');
  const about = at('id="settingsPageAbout"');
  assert.equal(html.split('id="automationPanel"').length, 2, "exactly one #automationPanel");
  const panel = at('id="automationPanel"');
  assert.ok(panel > engine && panel < about, "#automationPanel is inside the Engine page");
  assert.ok(!(panel > providers && panel < orbit), "#automationPanel is not inside the Providers page");
});

test("duplicated Customize sections are folded by default and keep their IDs", () => {
  for (const [foldId, innerId] of [
    ["customizeProvidersFold", "customizeProvidersGroup"],
    ["customizeCoreFold", "customizeCoreGroup"],
    ["customizeQuickJumpFold", "customizeQuickJumpFold"],
  ]) {
    const tag = html.match(new RegExp(`<details\\b[^>]*\\bid="${foldId}"[^>]*>`));
    assert.ok(tag, `${foldId} is a <details>`);
    assert.doesNotMatch(tag[0], /\bopen\b/, `${foldId} is closed by default`);
    assert.ok(html.includes(`id="${innerId}"`), `${innerId} kept`);
  }
});

function fakeGroup(text) {
  const classes = new Set();
  return {
    textContent: text, classes,
    classList: {
      add: c => classes.add(c), remove: c => classes.delete(c),
      toggle: (c, on) => { on ? classes.add(c) : classes.delete(c); },
      contains: c => classes.has(c),
    },
  };
}

test("cross-tab filter hides non-matching groups and restores on clear", () => {
  const script = html.match(/<script id="fwSettingsSearchScript">([\s\S]*?)<\/script>/)[1];
  const groups = [fakeGroup("Hook Timers & Custom Scripts"), fakeGroup("Theme"), fakeGroup("Hooks and timers helper")];
  const sheetClasses = new Set();
  const sheet = {
    classList: { add: c => sheetClasses.add(c), remove: c => sheetClasses.delete(c), contains: c => sheetClasses.has(c) },
    querySelectorAll: selector => {
      assert.equal(selector, ".settings-page .setting-group");
      return groups;
    },
  };
  let onInput;
  const input = { value: "", addEventListener: (type, fn) => { assert.equal(type, "input"); onInput = fn; } };
  const count = { hidden: true, textContent: "" };
  const ids = { settingsSheet: sheet, settingsSearchInput: input, settingsSearchCount: count };
  vm.runInNewContext(script, { document: { getElementById: id => ids[id] ?? null } });

  input.value = "Hook Timers";
  onInput();
  assert.ok(sheetClasses.has("is-searching"));
  assert.equal(count.hidden, false);
  assert.equal(count.textContent, "1 match");
  assert.deepEqual(groups.map(g => g.classes.has("is-search-hidden")), [false, true, true]);

  input.value = "";
  onInput();
  assert.ok(!sheetClasses.has("is-searching"));
  assert.equal(count.hidden, true);
  assert.ok(groups.every(g => !g.classes.has("is-search-hidden")));
});
