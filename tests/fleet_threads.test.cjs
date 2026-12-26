"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const { createRequire } = require("node:module");
const { JSDOM } = createRequire(require.resolve("../desktop/package.json"))("jsdom");
const asset = file => fs.readFileSync("web/assets/" + file, "utf8");

test("Fleet renders host badges and live work, pauses hidden polls and never invents an offline count", async t => {
  const html = fs.readFileSync("web/index.html", "utf8");
  assert.ok(html.includes('src="/assets/bundles/fleet-threads.js"'));
  const dom = new JSDOM(html.slice(html.indexOf('<section class="tab-panel" id="tab-fleet"'),
    html.indexOf("<!-- SIMPLE FLEET")), { runScripts: "outside-only", pretendToBeVisual: true });
  const win = dom.window;
  t.after(() => win.close());
  let tick;
  const paths = [];
  win.fwVisibleInterval = fn => { tick = fn; };
  win.fwPrivateFetch = async path => {
    paths.push(path);
    return { ok: true, json: async () => ({ hosts: [
      { host_name: "Local", status: "online", is_local: true, threads: [] },
      { host_name: "Desk", status: "online", threads: [
        { title: "<img>", model: "Model B", status: "running", current_activity: "Testing" },
      ] },
      { host_name: "Busy", status: "pending", threads: null },
      { host_name: "Away", status: "offline", threads: null },
    ] }) };
  };
  win.routes = await import("data:text/javascript;base64," + Buffer.from(asset("generated/v1-routes.js")).toString("base64"));
  win.eval(asset("operator_panel.js"));
  win.eval(asset("bundles/fleet-threads.js").replace('import("/assets/generated/v1-routes.js")', "Promise.resolve(window.routes)"));
  assert.equal(paths.length, 0);
  win.document.getElementById("tab-fleet").classList.add("is-active");
  await new Promise(resolve => win.setTimeout(resolve, 0));
  assert.deepEqual(paths, ["/v1/fleet/threads"]);
  const desk = win.document.querySelector('[data-host-name="Desk"]').closest("section");
  for (const text of ["1 active", "Model B", "Testing", "running", "<img>"]) assert.ok(desk.textContent.includes(text));
  assert.equal(desk.querySelector("img"), null);
  const busy = win.document.querySelector('[aria-label="Busy"]');
  assert.match(busy.textContent, /pending/);
  assert.doesNotMatch(busy.textContent, /0 active/);
  const away = win.document.querySelector('[aria-label="Away"]');
  assert.match(away.textContent, /offline/);
  assert.doesNotMatch(away.textContent, /0 active/);
  Object.defineProperty(win.document, "hidden", { value: true });
  await tick();
  assert.equal(paths.length, 1);
});
