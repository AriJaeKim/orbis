const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

function mount() {
  const calls = [];
  const controls = {url: {value: "https://peer.test:8444"}, username: {value: "worker"}, password: {value: "test-only"}};
  const form = {elements: controls};
  const status = {};
  const boxes = [{value:"codex", checked:false}, {value:"agy", checked:false}];
  const share = {querySelectorAll: () => boxes, querySelector: () => ({})};
  const make = () => ({
    children: [], append(...nodes) { this.children.push(...nodes); },
    replaceChildren(...nodes) { this.children = nodes; },
  });
  const panel = make();
  const list = make();
  const selectors = {"form":form, "[role=status]":status, "[data-share]":share, "[data-linked]":list};
  const section = {querySelector: key => selectors[key], open:true};
  const document = {
    getElementById: id => id === "overviewParallelLanesPanel" ? panel : null,
    createElement: tag => tag === "details" ? section : make()
  };
  const window = { setInterval(fn) { this.poll = fn; } };
  let peers = [];
  const fetch = async (url, opts) => {
    calls.push({url,opts});
    return {ok:true, json:async () => ({peers, policy:{local_capabilities:["os:linux","provider:codex"], max_heavy_jobs:2}})};
  };
  const code = fs.readFileSync(path.resolve(__dirname, "../web/assets/peer_nodes.js"), "utf8");
  const routes = fs.readFileSync(path.resolve(__dirname, "../web/assets/generated/v1-routes.js"), "utf8");
  const source = code.replace('import { V1_ROUTES } from "./generated/v1-routes.js";', routes.replaceAll("export ", ""));
  vm.runInNewContext(source, {window, document, fetch});
  assert.equal(panel.children[0],section);
  return {calls, form, share, boxes, window, section, list, set: rows => {peers = rows;}};
}
const event = {preventDefault() {}};

test("peer login stays on the local API and clears the password immediately", async () => {
  const {form,calls} = mount();
  const pending = form.onsubmit(event);
  assert.equal(form.elements.password.value, "");
  await pending;
  assert.equal(calls[0].url, "/v1/peers");
  assert.equal(calls[0].opts.redirect, "error");
  assert.deepEqual(JSON.parse(calls[0].opts.body), {action:"link", url:"https://peer.test:8444", username:"worker", password:"test-only"});
});
test("live peer data is text only, and offline nodes drop stale workers", async () => {
  const {window,list,set,calls} = mount();
  const peer = {node_id:"office",port:8444,status:"online",capacity:{ram_pct:22,active_heavy_jobs:1,capabilities:["provider:codex"]},
    agents:[{id:"<unsafe>",state:"working",model:"model-a"}]};
  set([peer]);
  await window.poll();
  const row = list.children[0];
  assert.equal(row.children[3].textContent, "<unsafe> · model-a · working");
  assert.equal(row.children[3].innerHTML, undefined);
  set([{node_id:"office", status:"login_required"}]);
  await window.poll();
  assert.match(list.children[0].children[0].textContent,/Sign in again/);
  assert.doesNotMatch(JSON.stringify(list),/unsafe/);
  await list.children[0].children.at(-1).onclick();
  assert.deepEqual(JSON.parse(calls.at(-1).opts.body),{action:"unlink",node_id:"office"});
});
test("sharing preserves unrelated balance policy and capabilities", async () => {
  const {section,share,boxes,calls} = mount();
  await section.ontoggle();
  assert.equal(boxes[0].checked,true);
  boxes[1].checked = true;
  await share.onsubmit(event);
  assert.equal(calls.at(-1).url, "/v1/delegation/balance/policy");
  assert.deepEqual(JSON.parse(calls.at(-1).opts.body),{local_capabilities:["os:linux","provider:codex","provider:agy"],max_heavy_jobs:2});
});
