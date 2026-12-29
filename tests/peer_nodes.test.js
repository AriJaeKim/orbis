const test = require("node:test");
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
  vm.runInNewContext(fs.readFileSync(filename, "utf8"), {window, document, fetch, AbortController, MutationObserver}, {
    filename, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
  });
  assert.equal(panel.children[0],section);
  return {document, deferPeer, button, output, backdrop, calls, options, projectForm, status, form, share, boxes, window, section, list, configArea,
    fail: (failed = true) => {ok = !failed; failure = typeof failed === "object" ? failed : null;}, set: (rows, data, config) => {peers = rows; t3 = data; config_sync = config;}};
}
test("settings without a backdrop skip the close observer", () => {
  assert.equal(mount(false).backdrop.close, undefined);
});
const event = {preventDefault() {}};

test("receiver generates locally and clears on expiry or settings close", async () => {
  const {button,output,window,calls,backdrop} = mount();
  await button.onclick();
  assert.equal(calls[0].url, "/v1/peers/pairing-code");
  assert.equal(calls[0].opts.method, "POST");
  assert.equal(output.textContent, "a".repeat(32));
  assert.equal(window.ttl, 300000);
  window.expire();
  assert.equal(output.textContent, "");
  const pending = button.onclick();
  backdrop.close();
  await pending;
  assert.equal(output.textContent, "");
});
test("sender clears the code immediately and omits password credentials", async () => {
  const {form,calls} = mount();
  form.elements.pairing_code.value = "b".repeat(32);
  const pending = form.onsubmit(event);
  assert.equal(form.elements.pairing_code.value, "");
  await pending;
  assert.deepEqual(JSON.parse(calls[0].opts.body), {
    action:"link", url:"https://peer.test:8444", pairing_code:"b".repeat(32)
  });
});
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
  const {window,list,set,calls,status} = mount();
  const peer = {node_id:"office",port:8444,status:"online",capacity:{ram_pct:22,active_heavy_jobs:1,capabilities:["provider:codex"]},
    runs:[{id:"<unsafe>",state:"working",model:"model-a"}]};
  set([peer]);
  await window.poll();
  const row = list.children[0];
  assert.equal(row.children[4].textContent, "<unsafe> · model-a · working");
  assert.equal(row.children[4].innerHTML, undefined);
  set([{node_id:"office", status:"login_required"}]);
  await window.poll();
  assert.match(list.children[0].children[0].textContent,/Sign in again/);
  assert.doesNotMatch(JSON.stringify(list),/unsafe/);
  await list.children[0].children.at(-1).onclick();
  assert.deepEqual(JSON.parse(calls.at(-1).opts.body),{action:"unlink",node_id:"office"});
  assert.match(status.textContent, /Remote sign-out unconfirmed/);
});
const flat = node => [node.textContent, ...(node.children || []).flatMap(flat)].filter(Boolean);
test("config sync shows each role and status, and sends role and sync actions", async () => {
  const {window, set, configArea, calls, status, fail} = mount();
  set([{node_id:"office", status:"online", role:"backup", sync_status:"stale"}], null,
    {local_role:"main", status:"in_sync", config_revision:7, last_sync_at_ms:1, error:null});
  await window.poll();
  const text = flat(configArea);
  assert.ok(text.includes("Main · In Sync"));
  assert.ok(text.includes("Backup · Stale"));
  assert.ok(text.some(t => t.startsWith("In Sync · Revision 7 · Last sync ")));
  const selects = configArea.children.flatMap(row => row.children || []).filter(node => node.onchange);
  assert.deepEqual(selects.map(s => s.value), ["main", "backup"]);
  selects[0].value = "worker";
  await selects[0].onchange();
  assert.equal(calls.at(-1).url, "/v1/peers");
  assert.deepEqual(JSON.parse(calls.at(-1).opts.body), {action:"set_role", role:"worker"});
  assert.equal(status.textContent, "Computer role saved.");
  selects[1].value = "main";
  await selects[1].onchange();
  assert.deepEqual(JSON.parse(calls.at(-1).opts.body), {action:"set_role", role:"main", node_id:"office"});
  await configArea.children.at(-1).onclick();
  assert.deepEqual(JSON.parse(calls.at(-1).opts.body), {action:"sync_config"});
  fail();
  await configArea.children.at(-1).onclick();
  assert.match(status.textContent, /Could not update config sync/);
  assert.ok(flat(configArea).includes("Main · In Sync"));
});
test("config sync names fallback and explains a stopped sync", async () => {
  const {window, set, configArea} = mount();
  set([], null, {local_role:"worker", status:"fallback_active", config_revision:3});
  await window.poll();
  assert.ok(flat(configArea).includes("Worker · Fallback Active"));
  set([], null, {local_role:"main", status:"stale", error:"another_main"});
  await window.poll();
  assert.ok(flat(configArea).includes("Another computer is also set as Main. Keep only one."));
});
test("sharing sends a partial local_capabilities patch without clobbering unrelated fields", async () => {
  const {section,share,boxes,calls} = mount();
  await section.ontoggle();
  assert.equal(boxes[0].checked,true);
  boxes[1].checked = true;
  await share.onsubmit(event);
  assert.equal(calls.at(-1).url, "/v1/delegation/balance/policy");
  assert.deepEqual(JSON.parse(calls.at(-1).opts.body),{local_capabilities:["os:linux","provider:codex","provider:agy"]});
});

test("disabling provider:codex then editing RAM 80->79 keeps provider:codex disabled", async () => {
  const {section,share,boxes,calls} = mount();
  await section.ontoggle();
  assert.equal(boxes[0].checked, true);
  // Disable provider:codex
  boxes[0].checked = false;
  await share.onsubmit(event);
  const disablePatch = JSON.parse(calls.at(-1).opts.body);
  assert.deepEqual(disablePatch, {local_capabilities:["os:linux"]});

  // Verify web/index.html persistProEnvPolicyToDaemon sends only gate fields (no local_capabilities)
  const indexHtml = require("./support/web_page.cjs").dashboardPage();
  const match = indexHtml.match(/async function persistProEnvPolicyToDaemon\(\)[\s\S]*?\n    \}/);
  assert.ok(match, "persistProEnvPolicyToDaemon must exist in web/index.html");
  assert.doesNotMatch(match[0], /\.\.\._proEnvPolicyCache/, "must not spread stale full policy cache");
  assert.match(match[0], /max_ram_pct/, "must patch max_ram_pct");
  assert.doesNotMatch(match[0], /local_capabilities/, "RAM edit must not overwrite local_capabilities");

  // Simulate daemon merge of both patches in sequence
  let policy = {max_ram_pct: 80, max_cpu_pct: 85, max_heavy_jobs: 2, local_capabilities: ["os:linux", "provider:codex"]};
  policy = {...policy, ...disablePatch};
  const ramPatch = {max_ram_pct: 79, max_cpu_pct: 85, max_heavy_jobs: 2};
  policy = {...policy, ...ramPatch};
  assert.equal(policy.max_ram_pct, 79);
  assert.deepEqual(policy.local_capabilities, ["os:linux"]);
});

test("read-only handoff and results stay on the local daemon", async () => {
  const {set, window, list, output, calls} = mount();
  set([{node_id:"office.test", status:"online", results:true, models:{codex:["model-a"]},
    capacity:{capabilities:["provider:codex"]},projects:[{id:"one",name:"Library",repoTag:"books"}],
    agents:[{provider:"codex",models:["model-a"]}], runs:[{id:"worker",model:"model-a",state:"completed"}]}]);
  await window.poll();
  const nodes = list.children[0].children;
  assert.equal(calls.at(-1).url, "/v1/peers?view=readiness");
  assert.deepEqual(nodes.filter(el => el.className === "lane-title").slice(1, 3).map(el => el.textContent), ["Available runners", "Recent workers"]);
  assert.equal(nodes.filter(el => el.textContent === "View result").length, 1);
  assert.ok(nodes.some(el => el.textContent === "Library · books"));
  await nodes.find(el => el.textContent === "View result").onclick();
  assert.equal(calls.at(-1).url, "/v1/delegates/office.test:worker");
  assert.match(output.textContent, /<img>/);
  assert.match(output.textContent, /done/);
  assert.match(output.textContent, /verified/);
  assert.equal(output.innerHTML, undefined);
  nodes.find(el => el.placeholder).value = "Summarize";
  await nodes.find(el => el.textContent === "Hand off to Library").onclick();
  assert.equal(calls.at(-1).url, "/v1/delegates");
  assert.deepEqual(JSON.parse(calls.at(-1).opts.body), {
    id:"del_uuid", parent_thread_id:"source", prompt:"Summarize", provider:"codex",
    model:"model-a", target_node:"office.test", remote_project_id:"one",
    task_kind:"research",permission_mode:"read_only"
  });
});

test("receiver explicitly selects active projects and can revoke all", async () => {
  const {section, projectForm, options, calls} = mount();
  await section.ontoggle();
  const boxes = options.children.map(label => label.children[0]);
  assert.deepEqual(boxes.map(b => b.checked), [true, false]);
  boxes[0].checked = false;
  await projectForm.onsubmit(event);
  assert.equal(calls.at(-1).url, "/v1/toggles");
  assert.equal(calls.at(-1).opts.method, "PATCH");
  assert.deepEqual(JSON.parse(calls.at(-1).opts.body), {fleet_sharing:{shared_project_ids:[]}});
});

const emptyPeers = {ok: true, json: async () => ({peers: []})};

for (const outcome of ["success", "failure"]) {
  test("in-flight peer " + outcome + " preserves a newly focused or dirty handoff", async () => {
    const { document, window, list, set, deferPeer } = mount();
    set([{ node_id: "office", status: "online", models: { codex: ["model-a"] },
      capacity: { capabilities: ["provider:codex"] }, projects: [{ id: "one", name: "Library" }] }]);
    await window.poll();
    const row = list.children[0];
    const task = row.children.find(el => el.placeholder);
    list.contains = node => node === task;
    list.querySelectorAll = () => [task];
    for (const mode of ["focused", "dirty", "both"]) {
      const request = deferPeer();
      const poll = window.poll();
      await request.started;
      document.activeElement = mode === "dirty" ? null : task;
      task.value = mode === "focused" ? "" : "Unsent draft";
      if (outcome === "success") request.resolve(emptyPeers);
      else request.reject(new Error("Offline"));
      await poll;
      assert.equal(list.children[0], row, mode);
      assert.equal(task.value, mode === "focused" ? "" : "Unsent draft");
      document.activeElement = null;
      task.value = "";
    }
  });
}

test("a stalled peer GET cannot overlap ticks or outlive collapse, hide or its deadline", async () => {
  const { window, document, calls, section, list, deferPeer } = mount();
  const first = deferPeer();
  const pending = window.poll();
  const options = await first.started;
  await window.poll();
  assert.equal(calls.length, 1);
  assert.equal(options.signal.aborted, false);
  section.open = false;
  await section.ontoggle();
  assert.equal(options.signal.aborted, true);
  const second = deferPeer();
  section.open = true;
  await section.ontoggle();
  const next = await second.started;
  first.resolve(emptyPeers);
  await pending;
  assert.equal(list.children.length, 0, "collapsed generation cannot render after reopening");
  await window.poll();
  assert.equal(calls.filter(c => c.url === "/v1/peers").length, 2);
  document.hidden = true;
  document.visibilitychange();
  assert.equal(next.signal.aborted, true);
  document.hidden = false;
  document.visibilitychange();
  second.reject(new Error("Late failure"));
  await new Promise(setImmediate);
  assert.equal(list.children.length, 0);
  const third = deferPeer();
  const timed = window.poll();
  const last = await third.started;
  assert.ok(window.ttl > 0 && window.ttl <= 10000);
  window.expire();
  assert.equal(last.signal.aborted, true);
  third.resolve(emptyPeers);
  await timed;
  assert.equal(list.children.length, 0);
  await window.poll();
  assert.equal(list.children[0].textContent, "No computers linked.");
});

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

const primary = "source.tailnet.example";
const standby = "standby.tailnet.example";
const mirror = {source_node: primary, source_thread_id: "mcp:launch:one", epoch: 4, title: "<img src=x>", auto_failover: false};

test("offline T3 mirror requires explicit release, local opt-in and epoch-pinned resume", async () => {
  const {window, list, calls, set} = mount();
  const checkpoint = {...mirror};
  set([{node_id: primary, status: "offline"}], {local_node: standby, checkpoints: [{standby, checkpoint}]});
  await window.poll();
  const row = () => list.children.at(-1).children[1].children;
  assert.equal(row()[0].textContent, primary);
  assert.equal(row()[1].textContent, "<img src=x>");
  assert.equal(row()[1].innerHTML, undefined);
  assert.equal(row().at(-1).disabled, true);
  const toggle = row()[2].children[0];
  assert.equal(toggle.checked, false);
  toggle.checked = true;
  await toggle.onchange();
  const lastPost = () => calls.filter(c => c.opts.method === "POST").at(-1);
  assert.equal(lastPost().url, "/v1/peers?scope=t3_auto");
  assert.equal(JSON.parse(lastPost().opts.body).auto_failover, true);
  checkpoint.tombstone_target_node = standby;
  await window.poll();
  const resume = row().at(-1);
  assert.equal(resume.textContent, "Resume in T3 here");
  assert.equal(resume.disabled, false);
  await resume.onclick();
  assert.equal(lastPost().url, "/v1/peers?scope=t3_resume");
  assert.deepEqual(JSON.parse(lastPost().opts.body), {source_node: primary, source_thread_id: "mcp:launch:one", epoch: 4});
  row().at(-2).value = "project-override";
  await row().at(-1).onclick();
  assert.equal(JSON.parse(lastPost().opts.body).project_id, "project-override");
});

test("resuming with a project ID clears only the submitted value and refreshes the transfer", async () => {
  const { window, document, list, calls, set } = mount();
  const checkpoint = { ...mirror, tombstone_target_node: standby };
  set([{ node_id: primary, status: "offline" }], { local_node: standby, checkpoints: [{ standby, checkpoint }] });
  await window.poll();
  const row = list.children.at(-1).children[1];
  const project = row.children.at(-2), resume = row.children.at(-1);
  assert.equal(resume.textContent, "Resume in T3 here");
  list.querySelectorAll = () => [project];
  list.contains = node => node === project;
  document.activeElement = project;
  project.value = " project-override ";
  checkpoint.resumed_thread_id = "new-thread";
  await resume.onclick();
  assert.equal(project.value, "");
  assert.equal(calls.at(-1).url, "/v1/peers?view=readiness");
  assert.ok(flat(list).includes("Transferred to " + standby + " · new-thread"));
  document.activeElement = null;
  await window.poll();
  assert.equal(calls.filter(c => c.url === "/v1/peers").length, 3);
});

test("resume preserves new edits, unrelated handoffs and unconfirmed project IDs", async () => {
  for (const mode of ["edit", "handoff", "failure", "after"]) {
    const { window, list, set, fail, deferPeer } = mount();
    const checkpoint = { ...mirror, tombstone_target_node: standby };
    set([{ node_id: primary, status: "online", models: { codex: ["one"] },
      capacity: { capabilities: ["provider:codex"] }, projects: [{ id: "one", name: "Library" }] }],
      { local_node: standby, checkpoints: [{ standby, checkpoint }] });
    await window.poll();
    const row = list.children.at(-1).children[1];
    const project = row.children.at(-2), resume = row.children.at(-1);
    const task = list.children[0].children.find(el => el.placeholder);
    list.querySelectorAll = () => [project, task];
    project.value = "submitted";
    if (mode === "failure") fail();
    const refresh = mode === "after" && deferPeer();
    const sent = resume.onclick();
    if (refresh) {
      await refresh.started;
      assert.equal(project.value, "");
      project.value = "new draft";
      refresh.resolve(emptyPeers);
    }
    if (mode === "edit") project.value = "new draft";
    if (mode === "handoff") task.value = "Unsent handoff";
    await sent;
    assert.equal(list.children.at(-1).children[1], row, mode);
    assert.equal(project.value, { edit: "new draft", after: "new draft", handoff: "", failure: "submitted" }[mode]);
    if (mode === "handoff") assert.equal(task.value, "Unsent handoff");
  }
});

test("T3 source drain and tombstone use only the selected linked computer", async () => {
  const {window, list, calls, set} = mount();
  const checkpoint = {...mirror};
  set([{node_id: standby, port: 8444, status: "online"}], {local_node: primary, checkpoints: [{standby, checkpoint}]});
  await window.poll();
  const action = () => list.children.at(-1).children[1].children.at(-1);
  await action().onclick();
  assert.equal(calls.find(c => c.opts.method === "POST").url, "/v1/peers?scope=t3_drain");
  checkpoint.resumed_thread_id = "new:thread";
  checkpoint.tombstone_target_node = standby;
  await window.poll();
  assert.equal(action().href, "https://" + standby + ":8444/?thread=t3%3Anew%3Athread");
  assert.equal(action().onclick, undefined);
});

test("an unacknowledged mirror shows as pending and cannot be transferred yet", async () => {
  const {window, list, set} = mount();
  const entry = {standby, checkpoint: {...mirror}, acknowledged: false};
  set([{node_id: standby, status: "online"}], {local_node: primary, checkpoints: [entry]});
  await window.poll();
  const row = () => list.children.at(-1).children[1].children;
  const waiting = "Waiting for " + standby + " to confirm the mirror";
  assert.equal(row().at(-1).disabled, true);
  assert.ok(row().some(n => n.textContent === waiting));
  assert.ok(row().some(n => n.textContent === "Cancel mirror"));
  delete entry.acknowledged;
  await window.poll();
  assert.equal(row().at(-1).disabled, false);
  assert.ok(!row().some(n => n.textContent === waiting));
});

test("only unfinished local mirrors and completed transfers offer removal", async () => {
  const {window, list, calls, set} = mount();
  for (const [local_node, stopping, released, resumed, label] of [
    [primary, false, false, false, "Cancel mirror"],
    [standby, false, false, false, null],
    [primary, true, false, false, null],
    [primary, false, true, false, null],
    [standby, false, true, false, null],
    [primary, false, true, true, "Forget checkpoint"],
    [standby, false, true, true, "Forget checkpoint"],
  ]) {
    const checkpoint = {...mirror, tombstone_target_node: released ? standby : null,
      resumed_thread_id: resumed ? "new:thread" : null};
    set([], {local_node, checkpoints: [{standby, stopping, checkpoint}]});
    await window.poll();
    const row = list.children.at(-1).children[1];
    const button = row.children.find(n => ["Cancel mirror", "Forget checkpoint"].includes(n.textContent));
    assert.equal(button?.textContent ?? null, label);
    if (!button) continue;
    await button.onclick();
    const post = calls.filter(c => c.opts.method === "POST").at(-1);
    assert.equal(post.url, "/v1/peers?scope=t3_forget");
    assert.deepEqual(JSON.parse(post.opts.body), {source_node: primary, source_thread_id: mirror.source_thread_id, epoch: mirror.epoch});
  }
});

test("a pending cancellation is explained and other failures stay generic", async () => {
  const {window, list, status, set, fail, calls} = mount();
  set([{node_id: standby, status: "online"}],
    {local_node: primary, checkpoints: [], threads: [{source_thread_id: mirror.source_thread_id, title: "Tests"}]});
  await window.poll();
  const area = list.children.at(-1);
  area.children.find(n => n["aria-label"] === "Local T3 thread").value = mirror.source_thread_id;
  const send = area.children.find(n => n.textContent === "Mirror to " + standby);
  for (const [code, message] of [["t3_cancel_pending", /earlier cancellation/],
    ["t3_publication_pending", /has not confirmed this mirror/], ["t3_busy", /Transfer unconfirmed/]]) {
    fail({error: {code}});
    await send.onclick();
    const post = calls.filter(c => c.opts.method === "POST").at(-1);
    assert.equal(post.url, "/v1/peers?scope=t3_mirror");
    assert.deepEqual(JSON.parse(post.opts.body), {source_node: primary,
      source_thread_id: mirror.source_thread_id, epoch: 0, standby});
    assert.match(status.textContent, message);
    fail(false);
  }
});

test("malformed peer data restores the unavailable message after clearing the list", async () => {
  const {section, window, list, set, fail} = mount();
  fail();
  await section.ontoggle();
  await new Promise(resolve => setImmediate(resolve));
  const error = list.children[0];
  assert.equal(error.textContent, "Peer status unavailable.");
  await window.poll();
  assert.equal(list.children[0], error);
  fail(false);
  set([{node_id: "broken", capacity: {}}]);
  await window.poll();
  assert.notEqual(list.children[0], error);
  assert.equal(list.children[0].textContent, "Peer status unavailable.");
});

test("peer polls skip equal lists and refresh nested capacity after failure", async () => {
  const {section, window, list, configArea, set, fail} = mount();
  await section.ontoggle();
  await new Promise(resolve => setImmediate(resolve));
  let writes = 0;
  for (const node of [list, configArea]) {
    const replace = node.replaceChildren;
    node.replaceChildren = function (...args) { writes++; replace.apply(this, args); };
  }
  await window.poll();
  await window.poll();
  assert.equal(writes, 0);
  const peer = ram_pct => ({node_id:"desk", status:"online", capacity:{ram_pct, capabilities:[]}});
  set([peer(10)]);
  await window.poll();
  assert.match(list.children[0].children[1].textContent, /10%/);
  set([peer(20)]);
  await window.poll();
  assert.match(list.children[0].children[1].textContent, /20%/);
  fail();
  await window.poll();
  assert.match(list.children[0].textContent, /unavailable/);
  fail(false);
  await window.poll();
  assert.match(list.children[0].children[1].textContent, /20%/);
});
