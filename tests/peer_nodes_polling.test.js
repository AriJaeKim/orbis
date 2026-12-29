const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

test("polling stops when Peer Nodes is collapsed or the tab is hidden", async () => {
  const calls = [];
  const docListeners = {};
  const panel = {children: [], append(...nodes) { this.children.push(...nodes); }};
  const make = () => ({
    selectedIndex: 0, setAttribute(k, v) { this[k] = v; }, children: [],
    append(...nodes) { this.children.push(...nodes); },
    replaceChildren(...nodes) { this.children = nodes; },
  });
  const form = {elements: {pairing_code: {value: ""}, password: {value: ""}, url: {value: ""}, username: {value: ""}}};
  const share = {querySelectorAll: () => [], querySelector: () => ({})};
  const projectForm = {querySelector: key => key === "button" ? {} : make()};
  const selectors = {
    "[data-options]": make(), "[data-projects]": projectForm, "[data-output]": {},
    "form": form, "[role=status]": {}, "[data-share]": share, "[data-linked]": make(),
  };
  const section = {...make(), querySelector: key => selectors[key], open: false};
  const document = {
    hidden: false,
    addEventListener(type, fn) { docListeners[type] = fn; },
    getElementById: id => ({overviewParallelLanesPanel: panel})[id],
    createElement: tag => tag === "details" ? section : make(),
  };
  let started = 0;
  let stopped = 0;
  let activeTick = null;
  const window = {
    addEventListener() {},
    clearTimeout() {},
    setTimeout() {},
    fwVisibleInterval(fn) { started++; activeTick = fn; return {fn}; },
    fwStopInterval() { stopped++; activeTick = null; },
  };
  const fetch = async url => {
    calls.push(url);
    return {ok: true, json: async () => ({peers: [], projects: [], toggles: {fleet_sharing: {shared_project_ids: []}}, policy: {local_capabilities: []}})};
  };
  const filename = path.resolve(__dirname, "../web/assets/peer_nodes.js");
  vm.runInNewContext(fs.readFileSync(filename, "utf8"), {window, document, fetch, AbortController}, {
    filename, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER,
  });
  assert.equal(started, 0, "collapsed section must not start polling on mount");

  section.open = true;
  await section.ontoggle();
  assert.equal(started, 1);
  assert.equal(stopped, 0);
  const peerCallsBeforeHidden = calls.filter(u => u === "/v1/peers").length;
  assert.equal(peerCallsBeforeHidden, 1);

  document.hidden = true;
  docListeners.visibilitychange();
  assert.equal(stopped, 1, "hiding tab must stop polling");
  assert.equal(activeTick, null);

  document.hidden = false;
  docListeners.visibilitychange();
  assert.equal(started, 2, "restoring visible tab while open must resume polling");
  await activeTick();
  assert.equal(calls.filter(u => u === "/v1/peers").length, 2);

  section.open = false;
  await section.ontoggle();
  assert.equal(stopped, 2, "collapsing section must stop polling");
  assert.equal(activeTick, null);
});
