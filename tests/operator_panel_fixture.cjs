"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const { createRequire } = require("node:module");
const { JSDOM } = createRequire(require.resolve("../desktop/package.json"))("jsdom");

const html = require("./support/web_page.cjs").dashboardPage();
const asset = name => fs.readFileSync("web/assets/" + name, "utf8");

async function openPanel(t, id, script, respond) {
  const markup = html.split("\n").find(line => line.includes('id="' + id + '"'));
  assert.ok(markup);
  const dom = new JSDOM(markup, {url: "https://daemon.test/", runScripts: "outside-only", pretendToBeVisual: true});
  const win = dom.window;
  t.after(() => win.close());
  const root = win.document.getElementById(id);
  const calls = [];
  win.confirm = () => true;
  win.fwPrivateFetch = async (path, opts) => {
    calls.push([path, opts.method, opts.body && JSON.parse(opts.body)]);
    assert.equal(opts.credentials, "same-origin");
    assert.equal(opts.redirect, "error");
    assert.equal(opts.cache, "no-store");
    if (opts.body) assert.equal(opts.headers["Content-Type"], "application/json");
    const body = await respond(path, opts.method, calls.at(-1)[2]);
    return {ok: !body.error, status: body.error ? 503 : 200, json: async () => body};
  };
  let tick;
  win.setInterval = callback => { tick = callback; return 1; };
  win.clearInterval = () => { tick = null; };
  root.getClientRects = () => [true];
  win.routes = await import("data:text/javascript;base64," + Buffer.from(asset("generated/v1-routes.js")).toString("base64"));
  for (const name of ["operator_panel.js", script]) {
    assert.ok(html.includes('src="/assets/' + name + '"'));
    win.eval(asset(name).replace('import("./generated/v1-routes.js")', "Promise.resolve(window.routes)"));
  }
  assert.equal(calls.length, 0);
  const flush = () => new Promise(resolve => win.setTimeout(resolve, 0));
  root.open = true;
  await flush();
  const button = label => {
    const btn = [...root.querySelectorAll("button")].find(b => b.textContent === label);
    assert.ok(btn, label + " missing in " + root.textContent);
    return btn;
  };
  const click = async label => { button(label).click(); await flush(); };
  const input = (name, value) => {
    const node = root.querySelector('[name="' + name + '"]');
    node.value = value;
    node.dispatchEvent(new win.Event("input", {bubbles: true}));
  };
  return {root, win, calls, click, button, input, flush, tick: async () => { tick?.(); await flush(); }};
}
module.exports = {openPanel};
