const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const nav = fs.readFileSync(path.join(__dirname, "../web/assets/collapsible_bottom_nav.js"), "utf8");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const markup = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8")
  .match(/<nav class="bottom-nav"[\s\S]*?<\/nav>/)[0];

function fixture(t) {
  const { window: w } = new JSDOM(markup + '<textarea id="orchDraft"></textarea>', { runScripts: "outside-only" });
  t.after(() => w.close());
  w.innerWidth = 390;
  w.matchMedia = () => ({ matches: true });
  const bar = w.document.querySelector(".bottom-nav");
  let height = 56;
  bar.getBoundingClientRect = () => ({ height });
  let resize;
  w.ResizeObserver = class {
    constructor(callback) { this.callback = callback; }
    observe(target) { if (target === bar) resize = this.callback; }
  };
  w.eval(nav);
  return { w, bar, setHeight(value) { height = value; resize(); } };
}

test("menu scaling updates reserved space without moving the bar off the bottom", t => {
  const { w, bar, setHeight } = fixture(t);
  const style = w.document.documentElement.style;
  assert.equal(style.getPropertyValue("--fw-bottom-nav-height"), "56px");
  for (const height of [84.25, 48]) {
    setHeight(height);
    assert.equal(style.getPropertyValue("--fw-bottom-nav-height"), Math.ceil(height) + "px");
    assert.equal(bar.style.bottom, "0px");
    assert.equal(bar.style.transform, "");
  }
});

for (const type of ["resize", "orientationchange", "pageshow", "fw-ui-scale-change", "fw-tab-change"]) {
  test(type + " restores mobile navigation and clears only stale composer focus", t => {
    const { w, bar } = fixture(t);
    const { body } = w.document;
    const draft = w.document.getElementById("orchDraft");
    draft.focus();
    bar.classList.add("is-scroll-hidden");
    w.dispatchEvent(new w.Event(type));
    assert.ok(!bar.classList.contains("is-scroll-hidden"));
    assert.ok(body.classList.contains("fw-composer-focused"));
    draft.remove();
    w.dispatchEvent(new w.Event(type));
    assert.ok(!body.classList.contains("fw-composer-focused"));
  });
}

test("visibility and outside presses recover a missed draft focusout", t => {
  const { w } = fixture(t);
  const { body } = w.document;
  for (const type of ["visibilitychange", "pointerdown"]) {
    body.classList.add("fw-composer-focused");
    body.dispatchEvent(new w.Event(type, { bubbles: true }));
    assert.ok(!body.classList.contains("fw-composer-focused"));
  }
});
