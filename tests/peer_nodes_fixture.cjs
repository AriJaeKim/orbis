const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

function mount(hasBackdrop = true) {
  const calls = [];
  const controls = {pairing_code:{value:""}, url: {value: "https://peer.test:8444"}, username: {value: "worker"}, password: {value: "test-only"}};
  const form = {elements: controls};
  const status = {};
  const boxes = [{value:"codex", checked:false}, {value:"agy", checked:false}];
  const share = {querySelectorAll: () => boxes, querySelector: () => ({})};
  const make = () => ({
    selectedIndex: 0, setAttribute(k,v) { this[k] = v; }, children: [], append(...nodes) { this.children.push(...nodes); },
    replaceChildren(...nodes) { this.children = nodes; },
  });
  const panel = make();
  const settings = make();
  const button = {}, output = {};
  const backdrop = {classList:{contains:()=>false}};
  class MutationObserver { constructor(fn) { backdrop.close = fn; } observe() {} }
  const list = make();
  const options = make();
  const configArea = make();
  const projectForm = {querySelector: key => key === "button" ? {} : options};
  const selectors = {"[data-options]":options, "[data-projects]":projectForm, "[data-output]":output, "form":form, "[role=status]":status,
    "[data-share]":share, "[data-linked]":list, "[data-config-sync]":configArea};
  const section = {...make(), querySelector: key => selectors[key], open:true};
  const document = {
    addEventListener(type, fn) { this[type] = fn; },
    getElementById: id => ({overviewParallelLanesPanel:panel,settingsPageGeneral:settings,settingsBackdrop:hasBackdrop ? backdrop : null})[id],
    createElement: tag => tag === "details" ? section : {...make(),querySelector:key=>({button,output})[key]}
  };
  const window = {
    __fwActiveChatThreadId:"source", crypto:{randomUUID:() => "uuid"},
    addEventListener(){}, clearTimeout(){},
    setTimeout(fn,ms){this.expire=fn;this.ttl=ms;}, setInterval(fn) { this.poll = fn; }
  };
  let peers = [], t3, config_sync, ok = true, nextPeer;
  function deferPeer() {
    const started = Promise.withResolvers(), response = Promise.withResolvers();
    nextPeer = { started, response };
    return { started: started.promise, resolve: response.resolve, reject: response.reject };
  }
  let failure;
  const fetch = async (url, opts) => {
    calls.push({url,opts});
    if (url === "/v1/peers" && (opts.method ?? "GET") === "GET" && nextPeer) {
      const {started, response} = nextPeer;
      nextPeer = null;
      started.resolve(opts);
      return response.promise; // Deliberately allow late completion after abort.
    }
    if (!ok && failure) return {ok, status:409, json:async () => failure};
    return {ok, json:async () => ({
      pairing_code:"a".repeat(32), expires_in_s:300,
      projects:[{id:"one",name:"One"},{id:"two",name:"Two"},{id:"old",archived:true}],
      toggles:{fleet_sharing:{shared_project_ids:["one"]}},
      delegate:{id:"office.test:worker",state:"completed",summary:"<img>",peer_receipt:{summary:"verified"},transcript:"done"},
      peers: url.endsWith("?view=readiness") ? peers : peers.map(({runs, agents, ...peer}) => ({...peer, agents:runs})),
      t3, config_sync, revoked:false, policy:{local_capabilities:["os:linux","provider:codex"], max_heavy_jobs:2}})};
  };
  const filename = path.resolve(__dirname, "../web/assets/peer_nodes.js");
  vm.runInNewContext(fs.readFileSync(filename, "utf8"), {window, document, fetch, AbortController, AbortSignal, MutationObserver}, {
    filename, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
  });
  assert.equal(panel.children[0],section);
  return {document, deferPeer, button, output, backdrop, calls, options, projectForm, status, form, share, boxes, window, section, list, configArea,
    fail: (failed = true) => {ok = !failed; failure = typeof failed === "object" ? failed : null;}, set: (rows, data, config) => {peers = rows; t3 = data; config_sync = config;}};
}
module.exports = mount;
