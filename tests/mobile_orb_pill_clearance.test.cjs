const { test } = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");

const ROOT = join(__dirname, "..");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const navScript = readFileSync(join(ROOT, "web/assets/collapsible_bottom_nav.js"), "utf8");
const markup = readFileSync(join(ROOT, "web/index.html"), "utf8").match(/<nav class="bottom-nav"[\s\S]*?<\/nav>/)[0];

test("flat navigation reuses the four bound targets, follows deep links and releases desktop styles", t => {
  const { window: w } = new JSDOM('<main class="app-main"><div id="tab-overview"><div class="fw-chats-main"></div></div></main>' + markup, { runScripts: "outside-only" });
  t.after(() => w.close());
  const nav = w.document.querySelector("nav");
  nav.getBoundingClientRect = () => ({ height: 68 });
  const mobile = { matches: true, addEventListener(_, fn) { this.change = fn; } };
  w.matchMedia = () => mobile;
  const clicks = [];
  nav.querySelectorAll("[data-tab]").forEach(b => b.onclick = () => clicks.push(b.dataset.tab));
  w.eval(navScript);
  assert.equal(w.document.querySelector("#fwNavOrbToggle, #fwNavPillClose, .bottom-orb-action"), null);
  const tabs = [...nav.children];
  assert.deepEqual(tabs.map(b => b.textContent.trim()), ["Now", "Chat", "Work", "System"]);
  assert.equal(nav.style.gridTemplateColumns, "repeat(4, minmax(0, 1fr))");
  assert.equal(nav.style.bottom, "0px");
  const chat = w.document.querySelector(".fw-chats-main");
  assert.equal(w.document.documentElement.style.getPropertyValue("--fw-bottom-nav-height"), "68px");
  assert.match(chat.style.paddingBottom, /--fw-bottom-nav-height/);
  assert.equal(chat.style.getPropertyValue("--fw-nav-orb-clearance"), "0px");
  tabs.forEach(b => {
    assert.equal(b.style.minHeight, "48px");
    b.click();
  });
  assert.deepEqual(clicks, tabs.map(b => b.dataset.tab));
  for (const [tab, label] of Object.entries({ home: "Now", overview: "Chat", quotas: "Work",
    fleet: "System", monitor: "System", constellation: "System" })) {
    w.dispatchEvent(new w.CustomEvent("fw-tab-change", { detail: { tab } }));
    assert.deepEqual([...nav.querySelectorAll(".is-active")].map(b => b.textContent.trim()), [label]);
    assert.equal(nav.querySelector('[aria-current="page"]').textContent.trim(), label);
  }
  mobile.matches = false;
  mobile.change();
  assert.equal(nav.style.display, "");
  assert.equal(chat.style.paddingBottom, "");
});

test("composer still minimizes, restores focus and persists independently of the navigation layout", t => {
  const { window: w } = new JSDOM(markup + '<section id="orchCompose"><button id="orchComposeMinBtn"></button>' +
    '<button id="orchComposePill" hidden></button><textarea id="orchDraft"></textarea></section>',
    { runScripts: "outside-only", url: "https://localhost" });
  t.after(() => w.close());
  w.eval(navScript);
  w.orchComposeMinBtn.click();
  assert.equal(w.document.activeElement, w.orchComposePill);
  assert.equal(w.localStorage.getItem("fw_orch_compose_collapsed"), "1");
  w.orchComposePill.click();
  assert.equal(w.document.activeElement, w.orchDraft);
  assert.equal(w.localStorage.getItem("fw_orch_compose_collapsed"), "0");
});
