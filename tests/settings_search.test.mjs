import test from "node:test";
import assert from "node:assert/strict";
import vm from "node:vm";
import { dashboardPage } from "./support/web_page.cjs";

const html = dashboardPage();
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

test("Customize controls live in the single Settings sheet with folded sections", () => {
  assert.doesNotMatch(html, /id="customizeFwBackdrop"/);
  for (const [foldId, innerId] of [
    ["settingsOverviewProvidersFold", "settingsOverviewProvidersList"],
    ["settingsCoreFold", "settingsCoreGroup"],
    ["settingsQuickJumpFold", "settingsQuickJumpGroup"],
  ]) {
    const tag = html.match(new RegExp(`<details\\b[^>]*\\bid="${foldId}"[^>]*>`));
    assert.ok(tag, `${foldId} is a <details>`);
    assert.doesNotMatch(tag[0], /\bopen\b/, `${foldId} is closed by default`);
    assert.ok(html.includes(`id="${innerId}"`), `${innerId} kept`);
  }
});

function item(selector, text = "", ...children) {
  const classes = new Set([selector]);
  return {
    textContent: text + children.map(child => child.textContent).join(""),
    children,
    getAttribute(name) { return this[name]; },
    matches: selectors => selectors.split(", ").some(s => classes.has(s)),
    classList: {
      toggle: (c, on) => on ? classes.add("." + c) : classes.delete("." + c),
      contains: c => classes.has("." + c),
    },
  };
}

function settings(...pages) {
  const script = html.match(/<script id="fwSettingsSearchScript">([\s\S]*?)<\/script>/)[1];
  const sheet = item("#settingsSheet");
  let onClick;
  const body = {
    addEventListener(type, fn) { assert.equal(type, "click"); onClick = fn; },
    querySelectorAll: selector => selector === ".settings-page" ? pages : [],
  };
  const count = { hidden: true, textContent: "" };
  let onInput, onChange;
  const input = { addEventListener(type, fn) { assert.equal(type, "input"); onInput = fn; } };
  const ids = { settingsSheet: sheet, settingsSheetBody: body, settingsSearchInput: input, settingsSearchCount: count };
  ids.settingsTabProviders = { click() { body.openedProviders = true; } };
  vm.runInNewContext(script, {
    document: { getElementById: id => ids[id] ?? null },
    MutationObserver: class {
      constructor(fn) { this.fn = fn; }
      observe(target) { assert.equal(target, body); onChange = this.fn; }
      disconnect() { onChange = null; }
    },
  });
  return {
    sheet, count, body, mount: () => onChange(),
    activate(tab) { onClick({ target: { closest: selector => tab.matches(selector) ? tab : null } }); },
    search(query) {
      body.scrollTop = 830;
      input.value = query;
      onInput();
      assert.equal(body.scrollTop, 0);
      return count.textContent;
    },
  };
}

const hidden = el => el.classList.contains("is-search-hidden");

test("cross-tab filter hides non-matching groups and restores on clear", () => {
  const groups = ["Hook Timers & Custom Scripts", "Theme", "Hooks and timers helper"].map(t => item(".setting-group", t));
  const { sheet, count, search } = settings(item(".settings-page", "", ...groups));
  assert.equal(search("Hook Timers"), "1 match");
  assert.ok(sheet.classList.contains("is-searching"));
  assert.equal(count.hidden, false);
  assert.deepEqual(groups.map(hidden), [false, true, true]);
  assert.equal(search(""), "");
  assert.ok(!sheet.classList.contains("is-searching"));
  assert.equal(count.hidden, true);
  assert.ok(groups.every(g => !hidden(g)));
});

test("provider tabs, nested cards and standalone switches compact across pages without changing tab state", () => {
  const reset = item(".setting-group", "Reset Layout (Per Page)");
  const handles = item(".switch-row", "Show Drawer Edge Handles");
  const general = item(".settings-page", "", reset, handles);
  general.classList.toggle("is-active", true);
  const advanced = item("[data-fwx-subtab]", "Advanced Granularity");
  const quick = item("[data-fwx-subtab]", "Quick Connect");
  quick["aria-selected"] = "true";
  const tabs = item(".fwx-subtabs", "", quick, advanced);
  const quickPane = item(".fwx-pane", "", item(".setting-group", "Quick Connect"));
  const advancedPane = item(".fwx-pane", "", item(".setting-group", "Per-Provider Granularity"));
  advancedPane.hidden = true;
  const shell = item("#fwxProvShell", "", tabs, quickPane, advancedPane);
  const providers = item(".settings-page", "", shell);
  const { search, count, body, mount } = settings(general, providers);
  assert.equal(search("Advanced Granularity"), "1 match");
  assert.ok([general, reset, handles, quick, quickPane, advancedPane].every(hidden));
  assert.ok([providers, shell, tabs, advanced].every(el => !hidden(el)));
  assert.equal(search("  QUICK  connect "), "2 matches");
  assert.ok(hidden(advanced) && !hidden(quick) && !hidden(quickPane));
  assert.equal(search("Per-Provider Granularity"), "1 match");
  assert.ok(!hidden(advancedPane) && hidden(tabs) && hidden(quickPane));
  assert.equal(search("Drawer Edge"), "1 match");
  assert.ok(!hidden(handles) && hidden(reset) && hidden(providers));
  const late = item(".setting-group", "Late unrelated control");
  general.children.push(late);
  body.scrollTop = 40;
  mount();
  assert.ok(hidden(late));
  assert.equal(body.scrollTop, 40, "background rendering must not jump the reader");
  assert.equal(search("no such control"), "0 matches");
  assert.ok(hidden(general) && hidden(providers));
  search("");
  assert.ok(count.hidden);
  assert.ok(general.classList.contains("is-active") && !providers.classList.contains("is-active"));
  assert.ok(advancedPane.hidden);
  assert.equal(quick.tabIndex, 0);
  assert.equal(advanced.tabIndex, -1);
  function restored(node) {
    assert.ok(!hidden(node));
    node.children.forEach(restored);
  }
  restored(general);
  restored(providers);
});

test("activating an inactive provider tab result reveals its normal content", () => {
  const tab = item("[data-fwx-subtab]", "Advanced Granularity");
  const { search, activate, count, body } = settings(item(".settings-page", "", tab));
  search("Advanced Granularity");
  assert.equal(tab.tabIndex, 0);
  tab["aria-selected"] = "true";
  activate(tab);
  assert.ok(body.openedProviders);
  assert.ok(count.hidden);
  assert.equal(tab.tabIndex, 0);
});

test("search overrides desktop grid positions, custom heights and inactive pane styles", () => {
  const scope = "#settingsSheet.is-searching #settingsSheetBody";
  const css = html.slice(html.indexOf(scope), html.indexOf("details.settings-fold {", html.indexOf(scope)));
  assert.match(css, /:is\(\.settings-page, \.fwx-pane\):not\(\.is-search-hidden\)\s*\{[^}]*display: flex !important/);
  assert.match(css, /\[data-size-card\]\s*\{[^}]*min-height: 0 !important/);
  assert.match(css, /\.is-search-hidden\s*\{\s*display: none !important/);
});
