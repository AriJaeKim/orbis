"use strict";
const test = require("node:test");
require("../web/assets/schedule-run.js");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("./support/web_page.cjs").dashboardPage();
const slice = (a,b) => html.slice(html.indexOf(a),html.indexOf(b,html.indexOf(a)));
const scheduleSource = require("./chat_thread_selection.cjs")(html)
  + slice("function scheduleActivity(", "function collectScheduledItems(")
  + slice("function openScheduleAsThread(", "function collectSubagentEntries(");
function el(tag, className, textContent) {
  return { tag, className, textContent, dataset:{}, children:[], style:{}, classList:{toggle(){}},
    add(item){ this.append(item); }, append(...items){ this.children.push(...items); }, appendChild(item){ this.append(item); },
    replaceChildren(...items){ this.children=items; }, get options(){ return this.children; },
    addEventListener(name,fn){ this[name]=fn; }, setAttribute(){}, close(){}, focus(){} };
}
const document = { createElement:el, body:el("body") };
test("schedule detail renders complete replies and preserves collapse data and legacy fallback",async()=>{
  const streamEl = el("div");
  const full = "First line\n\t東京🪐\n".repeat(250);
  const legacy = { id:"daily", name:full };
  const firstRun = {run_number:1,summary:"old",output:""};
  const context = { document,streamEl,window:{},activeThreadId:"other",MAIN_CONSOLE_ID:"main-console",
    allSchedules:[legacy],allThreads:[],renderThreadList(){},setDrawerOpen(){},
    titleEl:el("span"),orchTitleEl:el("h2"),srcTagEl:null,isDockedOrch:false,
    fetchChatList:async url=>{
      assert.equal(url,"/v1/schedules/daily");
      return {schedule:{run_history:[firstRun,{run_number:2,occurrence_id:"occ:daily:2:1",summary:"preview",output:full}]}};
    }};
  const open=vm.runInNewContext(scheduleSource+";openScheduleAsThread",context);
  await open("daily","");
  for (const header of [context.titleEl,context.orchTitleEl]) assert.equal(header.children[0].textContent,full);
  const [first,last]=streamEl.children;
  assert.equal(first.children[1].textContent,"old");
  assert.equal(last.children[1].textContent,full);
  assert.equal(last.dataset.rawMessage,full);
  assert.equal(last.dataset.replyId,"occ:daily:2:1");
  assert.match(last.children[0].textContent,/Run #2/);
  streamEl.replaceChildren();
  legacy.run_history=[firstRun];
  context.fetchChatList=async()=>{throw Error("legacy daemon");};
  await open("daily","");
  assert.equal(streamEl.children[0].dataset.rawMessage,"old");
});
test("queued history stays idle until the same occurrence starts running", () => {
  const stream = el("div");
  const {renderScheduleHistory, scheduleRunChanged} = vm.runInNewContext(
    scheduleSource + ";({renderScheduleHistory, scheduleRunChanged})",
    {document, window:{}, reattachWorkingTurn(){}}
  );
  const queued = {run_number:1, status:"pending", run_status:"queued"};
  renderScheduleHistory(stream, {run_history:[queued]});
  const [row] = stream.children;
  assert.match(row.children[0].textContent, /queued/);
  assert.equal(row.dataset.rawMessage, "Queued");
  assert.equal(row.dataset.streaming, "false");
  const running = {...queued, run_status:"running"};
  assert.equal(scheduleRunChanged(running, queued), true);
  renderScheduleHistory(stream, {run_history:[running]});
  assert.equal(stream.children[0].dataset.streaming, "true");
  assert.match(stream.children[0].dataset.rawMessage, /Currently running/);
});
test("drawer schedules load full artifacts without discarding previews or trusting file paths", async () => {
  const streamEl = el("div"), requests = [];
  const output = "inline preview";
  const run = { output, summary:"short", truncated:true, artifact_ref:"never/fetch/this.full" };
  const runs = [
    {...run, run_number:1}, {...run, run_number:2}, {...run, run_number:3},
    {...run, run_number:4, truncated:false}, {...run, run_number:5, artifact_ref:null},
    {...run, run_number:null}, {...run, run_number:6}
  ];
  const full = "東京 <example>\n".repeat(9000) + "FINAL";
  let finish;
  const pending = new Promise(resolve => { finish = resolve; });
  const context = {
    document, streamEl, window:{}, activeThreadId:"other", MAIN_CONSOLE_ID:"main-console",
    allSchedules:[], allThreads:[], renderThreadList(){}, setDrawerOpen(){},
    collectScheduledItems:()=>[{_scheduleObj:{id:"daily", run_history:[{summary:"stale"}]}}],
    titleEl:null, orchTitleEl:null, srcTagEl:null, isDockedOrch:false,
    fetchChatList:async url=>{
      requests.push(url);
      if (url === "/v1/schedules/daily") return {schedule:{run_history:runs}};
      if (url.endsWith("/1/artifact")) return pending;
      if (url.endsWith("/2/artifact")) throw Error("unavailable");
      if (url.endsWith("/3/artifact")) return {output:"start … end", artifact_truncated:true};
      return {output, truncated:true}; // Pruned between detail and artifact requests.
    }
  };
  const open = vm.runInNewContext(scheduleSource
    + ";openScheduleAsThread", context);
  await open("daily");
  assert.deepEqual(requests, ["/v1/schedules/daily", ...[1,2,3,6].map(n=>"/v1/schedules/daily/runs/"+n+"/artifact")]);
  const [first, failed, clipped, complete, expired, unnumbered, pruned] = streamEl.children;
  assert.match(first.children[0].textContent, /Loading full output/);
  assert.equal(first.children[1].textContent, output);
  finish({output:full, truncated:true, artifact_truncated:false});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(first.children[1].textContent, full);
  assert.equal(first.dataset.rawMessage, full);
  assert.doesNotMatch(first.children[0].textContent, /Loading|clipped|unavailable/);
  assert.doesNotMatch(complete.children[0].textContent, /unavailable/);
  for (const row of [failed, expired, unnumbered, pruned]) {
    assert.equal(row.children[1].textContent, output);
    assert.equal(row.dataset.rawMessage, output);
    assert.match(row.children[0].textContent, /unavailable/);
  }
  assert.equal(clipped.children[1].textContent, "start … end");
  assert.match(clipped.children[0].textContent, /clipped at 4 MiB/);
});
test("console and delegate labels use the dedicated thread unless a target is specified",()=>{
  const label=vm.runInNewContext(slice("function fwsOutputLabel(", "function openScheduleActionMenu(")+";fwsOutputLabel");
  assert.equal(label({execution_mode:"console"}),"Dedicated thread");
  assert.equal(label({execution_mode:"console",target_thread_id:"main-console"}),"Dedicated thread");
  assert.equal(label({execution_mode:"delegate",target_thread_id:""}),"Delegate \u00b7 Dedicated thread");
  assert.equal(label({execution_mode:"delegate",target_thread_id:"team"}),"Delegate \u00b7 team");
  assert.equal(label({route:"work_thread",execution_mode:"console"}),"Dedicated Work Thread");
  assert.equal(label({route:"backlog",backlog_repo:"owner/repo"}),"Backlog \u00b7 owner/repo");
});
test("native schedule editor defaults new schedules to a work thread and round-trips all modes",async()=>{
  const fields={}, calls=[];
  const catalog = { bonsai: ["bonsai-27b", "qwen4-35b"], ollama: ["qwen4-35b"], codex: ["gpt-6.3-astra"] };
  const window = { fwScheduleModels: provider =>
    new Map([["", "Auto"], ...(catalog[provider] || []).map(id => [id, id])]) };
  const ctx={document,el,window,Option:function(text,value){return {...el("option","",text),value};},$:()=>null,TextEncoder,clearTimeout(){},setTimeout(){},fwsBtn:()=>el("button"),
    fwsField:(label,input)=>fields[label]=input,fwsToast(){},fwsRefresh(){},fwsEnabled:s=>s.status==="active",
    fwsCall:(...args)=>calls.push(args),FWS:{presets:[],providers:["auto","bonsai","ollama","codex"],providerLabels:{},units:[["hours",3600]],promptMaxBytes:8192}};
  const dialog=vm.runInNewContext(slice("function fwsBuildDialog()", "function fwsOpenDialog(")+";fwsBuildDialog()",ctx);
  dialog.fwsLoad(null);
  const submit=()=>dialog.children[0].submit({preventDefault(){}});
  const mode=fields["Execution Mode"];
  assert.deepEqual(mode.options.map(o=>o.textContent),["Main Console","Subagent (Delegate)","Direct CLI"]);
  fields.Title.value="Daily"; fields.Prompt.value="Run";
  await submit();
  assert.equal(calls[0][0],"POST");
  assert.equal(calls[0][2].execution_mode,"console");
  assert.equal(calls[0][2].route,"work_thread");
  assert.equal("target_thread_id" in calls[0][2],false);
  assert.equal(calls[0][2].cadence.interval_secs,3600);
  assert.equal(calls[0][2].use_schedule_provider,undefined);
  const route=fields.Route;
  mode.value="direct";
  await submit();
  assert.equal(calls.length,1); // A work thread needs Console or Delegate.
  route.value="backlog"; route.change();
  await submit();
  assert.equal(calls.length,1); // Backlog needs a repo.
  fields["Backlog Repo"].value=" owner/repo ";
  await submit();
  assert.equal(calls[1][2].route,"backlog");
  assert.equal(calls[1][2].backlog_repo,"owner/repo");
  assert.equal("target_thread_id" in calls[1][2],false);
  calls.length=1;
  // Schedules saved before routes existed load as the legacy thread route.
  const {route:_omit,...legacy}=calls[0][2];
  dialog.fwsLoad({...legacy,id:"daily",execution_mode:"delegate",target_thread_id:"team"});
  assert.equal(route.value,"thread");
  assert.equal(mode.value,"delegate");
  const provider=fields.Provider;
  const choices=()=>provider.options.filter(o=>!o.hidden && !o.disabled).map(o=>o.value);
  assert.deepEqual(choices(),["auto","codex"]);
  mode.value="console"; mode.change();
  assert.deepEqual(choices(),["auto","bonsai","ollama","codex"]);
  provider.value="ollama"; fields.Model.value="qwen4-35b";
  mode.value="delegate"; mode.change();
  assert.equal(provider.value,"auto");
  assert.equal(fields.Model.value,"");
  assert.equal(fields["Target Thread"].value,"team");
  mode.value="direct"; fields["Target Thread"].value="another";
  await submit();
  assert.equal(calls[1][0],"PATCH");
  assert.equal(calls[1][1],"/daily");
  assert.equal(calls[1][2].execution_mode,"direct");
  assert.equal(calls[1][2].route,"thread");
  assert.equal(calls[1][2].target_thread_id,"another");

  dialog.fwsLoad({...calls[0][2],id:"daily",provider:"codex",model:"gpt-6.3-astra",use_schedule_provider:true});
  const pin = dialog.children[0].children.find(node =>
    node.children.some(child => child.textContent === "Use the schedule's provider and model")).children[0];
  assert.equal(pin.checked,true);
  assert.equal(provider.disabled,false);
  await submit();
  assert.equal(calls[2][2].use_schedule_provider,true);
  assert.equal(calls[2][2].model,"gpt-6.3-astra");
  let focused=false;
  provider.focus=()=>{ focused=true; };
  provider.value="auto";
  await submit();
  assert.equal(calls.length,3);
  assert.equal(focused,true);
  pin.checked=false; pin.change();
  assert.equal(provider.disabled,true);
  await submit();
  assert.equal(calls[3][2].use_schedule_provider,false);
  const bonsai = {...calls[0][2],id:"daily",provider:"bonsai",model:"Qwen4-custom"};
  dialog.fwsLoad({...bonsai,use_schedule_provider:true});
  const models = () => fields.Model.options.map(o=>o.value);
  assert.deepEqual(models(),["","bonsai-27b"]);
  assert.equal(fields.Model.value,"");
  dialog.fwsLoad(bonsai);
  assert.ok(models().includes("Qwen4-custom"));
  pin.checked=true; pin.change();
  assert.deepEqual(models(),["","bonsai-27b"]);
  provider.value="ollama"; provider.change();
  assert.ok(models().includes("qwen4-35b"));
  provider.value="bonsai"; provider.change();
  assert.deepEqual(models(),["","bonsai-27b"]);
  for (const stale of ["auto","codex"]) {
    dialog.fwsLoad({...calls[0][2],id:"daily",provider:stale,model:"old"});
    await submit();
    const patch=calls.at(-1)[2];
    for (const key of ["provider","model","use_schedule_provider"]) assert.equal(key in patch,false);
  }
});

test("BL-0021: schedule dialog omits cadence on title-only PATCH and includes it on create or cadence edits", async () => {
  const fields = {}, calls = [];
  const ctx = {
    document, el, window: {}, Option: function(text, value) { return { ...el("option", "", text), value }; },
    $: () => null, TextEncoder, clearTimeout() {}, setTimeout() {},
    fwsBtn: (text, cls, click) => Object.assign(el("button", cls, text), { click }),
    fwsField: (label, input) => { fields[label] = input; return input; },
    fwsToast() {}, fwsRefresh() {}, fwsEnabled: s => s.status === "active",
    fwsCall: (...args) => calls.push(args),
    FWS: { presets: [], providers: ["auto", "codex"], providerLabels: {}, units: [["minutes", 60], ["hours", 3600]], promptMaxBytes: 8192 }
  };
  const dialog = vm.runInNewContext(slice("function fwsBuildDialog()", "function fwsOpenDialog(") + ";fwsBuildDialog()", ctx);
  const submit = () => dialog.children[0].submit({ preventDefault() {} });
  const form = dialog.children[0];
  const intRow = form.children[3];
  const numInput = intRow.children[1];
  const unitSelect = intRow.children[2];
  const cronRow = form.children[4];
  const cronInput = cronRow.children[0];
  const cadBtns = fields.Cadence.children;

  // Create always includes cadence
  dialog.fwsLoad(null);
  fields.Title.value = "Health Check";
  fields.Prompt.value = "Check services";
  await submit();
  assert.equal(calls[0][0], "POST");
  assert.deepEqual({ ...calls[0][2].cadence }, { kind: "interval", interval_secs: 3600 });

  // Title-only edit must omit cadence so daemon preserves next_run_at_ms
  dialog.fwsLoad({
    id: "hc-1", name: "Health Check", prompt: "Check services", provider: "auto",
    execution_mode: "console", route: "work_thread", status: "active",
    cadence: { kind: "interval", interval_secs: 1800 }
  });
  fields.Title.value = "Health Check Renamed";
  await submit();
  assert.equal(calls[1][0], "PATCH");
  assert.equal(calls[1][1], "/hc-1");
  assert.equal(calls[1][2].name, "Health Check Renamed");
  assert.equal("cadence" in calls[1][2], false, "unchanged cadence must be omitted from PATCH");

  // Intentional interval edit must include updated cadence
  numInput.value = "45";
  unitSelect.value = "60";
  await submit();
  assert.equal(calls[2][0], "PATCH");
  assert.deepEqual({ ...calls[2][2].cadence }, { kind: "interval", interval_secs: 2700 });

  // Switching back to original loaded cadence omits cadence again
  numInput.value = "30";
  unitSelect.value = "60";
  await submit();
  assert.equal("cadence" in calls[3][2], false);

  // Switching to cron includes cron cadence
  cadBtns[1].click();
  cronInput.value = "15 9 * * *";
  await submit();
  assert.deepEqual({ ...calls[4][2].cadence }, { kind: "cron", expression: "15 9 * * *" });
});

test("BL-0024: parseScheduleCadence rejects unsupported text, zero, and <60s and blocks save before writes or HTTP", async () => {
  const cadenceSrc = slice("  const MIN_SCHED_INTERVAL_SECS = 60;", "  async function apiJson(");
  const parsed = vm.runInNewContext("const DEFAULT_SCHED_INTERVAL_SECS = 3600;\n" + cadenceSrc + "\nparseScheduleCadence", {});

  for (const [input, expected] of [
    ["hourly", { valid: true, cadence: "interval", every_secs: 3600, label: "hourly" }],
    ["every 1h", { valid: true, cadence: "interval", every_secs: 3600, label: "hourly" }],
    ["daily", { valid: true, cadence: "interval", every_secs: 86400, label: "daily" }],
    ["every 60s", { valid: true, cadence: "interval", every_secs: 60, label: "every 60s" }],
    ["every 30m", { valid: true, cadence: "interval", every_secs: 1800, label: "every 30m" }],
    ["0 9 * * *", { valid: true, cadence: "cron", cron: "0 9 * * *", label: "0 9 * * *" }],
    ["*/15 8-18 * * 1-5", { valid: true, cadence: "cron", cron: "*/15 8-18 * * 1-5", label: "*/15 8-18 * * 1-5" }],
  ]) {
    assert.deepEqual({ ...parsed(input) }, expected, `valid cadence: ${input}`);
  }

  const badCadences = [
    "", "   ", "0", "every 0s", "every 0m", "every 0h", "every 1s", "every 30s", "every 59s",
    "weekdays", "every tuesday", "0 9 * *", "0 9 * * * *",
    "99 99 * * *", "60 * * * *", "0 24 * * *", "0 9 0 * *", "0 9 32 * *", "0 9 * 13 *", "0 9 * * 7",
    "*/0 * * * *", "10-5 * * * *", "run this every morning now",
  ];
  for (const bad of badCadences) {
    const res = parsed(bad);
    assert.equal(res.valid, false, `expected invalid for: ${JSON.stringify(bad)}`);
    assert.equal(typeof res.error, "string");
    assert.ok(res.error.length > 0);
  }

  const fields = [
    { key: "name", label: "Schedule Name", type: "text", required: true },
    { key: "cadence", label: "Cadence / Cron", type: "text", required: true },
    { key: "provider", label: "Provider", type: "provider_select" },
    { key: "execution_mode", label: "Execution Mode", type: "select", options: ["console", "delegate", "direct"] },
    { key: "prompt", label: "Prompt", type: "textarea", required: true },
  ];
  const feedback = [];
  let apiCalls = 0, storeWrites = 0, closed = 0, cadenceFocused = false;
  const ctx = {
    DEFAULT_SCHED_INTERVAL_SECS: 3600,
    CUSTOM_CONFIG_MAX_NAME_LEN: 120,
    CUSTOM_CONFIG_MAX_BODY_LEN: 8192,
    document: { ...document, querySelector: () => null }, dlgFields: el("div"), dlgSaveBtn: {},
    DOMAIN_SCHEMAS: { schedules: { fields, supportsDaemonApi: true, titleOf: e => e.name } },
    activeDomain: "schedules", activeEditingId: null, dlgEnabledToggle: null,
    readStore: () => ({ schedules: [] }), slugify: s => s,
    getProviderOptions: () => [{ value: "auto", label: "auto" }],
    setFeedback: (...args) => feedback.push(args),
    apiJson: async () => { apiCalls++; return { ok: true, status: 200, data: { id: "s1" } }; },
    writeStore: () => { storeWrites++; },
    renderCustomConfigLists() {}, toast() {},
    closeModal: () => { closed++; },
  };
  vm.runInNewContext(
    cadenceSrc +
    slice("function buildFormFields(domainKey,", "function openCustomConfigModal(") +
    slice("async function saveActiveModalEntry(", "async function toggleCustomEntry("),
    ctx
  );
  ctx.buildFormFields("schedules", { name: "Bad", cadence: "every 30s", provider: "auto", execution_mode: "console", prompt: "Ping" });
  ctx.activeFieldControls.cadence.focus = () => { cadenceFocused = true; };
  await ctx.saveActiveModalEntry();
  assert.equal(apiCalls, 0, "must not send HTTP request on invalid cadence");
  assert.equal(storeWrites, 0, "must not write local store on invalid cadence");
  assert.equal(closed, 0, "must keep modal open on invalid cadence");
  assert.equal(cadenceFocused, true);
  assert.equal(feedback.at(-1)[1], "is-err");
  assert.match(feedback.at(-1)[0], /at least 60 seconds/i);

  ctx.activeFieldControls.cadence.value = "every tuesday";
  await ctx.saveActiveModalEntry();
  assert.equal(apiCalls, 0);
  assert.equal(storeWrites, 0);
  assert.equal(feedback.at(-1)[1], "is-err");
  assert.match(feedback.at(-1)[0], /Unsupported cadence/i);

  ctx.activeFieldControls.cadence.value = "every 15m";
  await ctx.saveActiveModalEntry();
  assert.equal(apiCalls, 1);
  assert.equal(storeWrites, 1);
  assert.equal(closed, 1);
});

test("custom schedules filter Delegate providers and keep rejected edits open", async () => {
  const fields = [{key:"provider",type:"provider_select"},
    {key:"execution_mode",type:"select",options:["console","delegate","direct"]}];
  const feedback = [];
  const ctx = {
    document:{...document,querySelector:()=>null}, dlgFields:el("div"), dlgSaveBtn:{},
    DOMAIN_SCHEMAS:{schedules:{fields,supportsDaemonApi:true}}, activeDomain:"schedules",
    activeEditingId:null, dlgEnabledToggle:null, readStore:()=>({}), slugify:s=>s,
    getProviderOptions:()=>["auto","bonsai","ollama","codex"].map(value=>({value,label:value})),
    parseScheduleCadence:()=>({every_secs:60}), setFeedback:(...args)=>feedback.push(args),
    apiJson:async()=>({ok:false,status:400,data:{error:{message:"Unsupported provider"}}}),
    writeStore:()=>assert.fail("rejected edits must not be saved locally"),
    closeModal:()=>assert.fail("keep the modal open")
  };
  vm.runInNewContext(slice("function buildFormFields(domainKey,", "function openCustomConfigModal(")
    + slice("async function saveActiveModalEntry(", "async function toggleCustomEntry("), ctx);
  ctx.buildFormFields("schedules",{execution_mode:"delegate",provider:"bonsai"});
  const {provider,execution_mode:mode} = ctx.activeFieldControls;
  const choices = ()=>provider.options.filter(o=>!o.hidden && !o.disabled).map(o=>o.value);
  assert.deepEqual(choices(),["auto","codex"]);
  assert.equal(provider.value,"auto");
  mode.value="direct"; mode.change();
  assert.equal(choices().length,4);
  provider.value="ollama"; mode.value="delegate"; mode.change();
  assert.equal(provider.value,"auto");
  await ctx.saveActiveModalEntry();
  assert.match(feedback.at(-1)[0],/400.*Unsupported provider/);
  assert.equal(feedback.at(-1)[1],"is-err");
  assert.equal(ctx.dlgSaveBtn.disabled,false);
});

test("Schedules opens the linked chat while retaining separate menu and keyboard controls", () => {
  const opened = [], menus = [];
  const ctx = {
    ScheduleRun, FWX_W4_DEMO:false, window:{__fwLoadChatThread:(...args)=>opened.push(args)},
    fwsBtn:(_label,_cls,click)=>({click}), openScheduleActionMenu:(kind, item)=>menus.push([kind,item])
  };
  const wire = vm.runInNewContext(slice("function wireScheduleRow(", "function openScheduleActionMenu(")+"wireScheduleRow",ctx);
  const native = {id:"night", target_thread_id:"shared"}, t3 = {task_id:"daily",thread_id:"child",last_run_status:"running"};
  for (const [kind, item] of [["fw",native],["t3",t3]]) {
    const row = el("div"), right = el("div");
    wire(row, right, kind, item, "Task");
    right.children.at(-1).click({stopPropagation(){}});
    row.keydown({target:right.children[0], key:"Enter"});
    row.keydown({target:row, key:"Enter", preventDefault(){}});
    assert.equal(row.dataset.runSchedule, kind === "fw" ? native.id : undefined);
  }
  assert.deepEqual(menus,[["fw",native],["t3",t3]]);
  assert.deepEqual(opened.map(args=>args[0]),["schedule:night","t3:child"]);
  assert.equal(opened[0][3].schedule,native);
  assert.equal(opened[1][2].status,"running");
});

test("Fleet keeps full native and T3 names, destinations and run summaries", () => {
  const name = "????".repeat(60), output = "destination".repeat(40), summary = (name + "\n").repeat(6);
  const list = el("div");
  const context = { el, document, ScheduleRun, idle:false, CFG:{schedMax:10}, T3S:{}, FWX_W4_DEMO:true,
    $:()=>({querySelector:sel=>sel.endsWith("list") ? list : el("span")}),
    t3SchedLabel:()=>"daily", fwsCadenceLabel:()=>"daily", fwsOutputLabel:s=>s.output_thread,
    fwsEnabled:()=>false, fwsIsoFrom:()=>null, FWS:{nameMax:96} };
  vm.runInNewContext(slice("function wireScheduleRow(", "function openScheduleActionMenu("), Object.assign(context, { fwsBtn: el }));
  const render = vm.runInNewContext(slice("function renderSched(st,", "function t3LocalInput(")+"renderSched",context);
  render({items:[{task_id:"t3",title:name,output_thread:output}]});
  vm.runInNewContext(slice("function fwsStatus(s)", "async function fwsRun("), context);
  const native = vm.runInNewContext(slice("const renderRow = (s) =>", "const validItems = items.filter")+"renderRow",context);
  for (const row of [list.children[0],native({id:"fw",name,output_thread:output})]) {
    const [title,sub] = row.children[0].children;
    assert.equal(title.textContent,name);
    assert.ok(sub.textContent.includes(output));
  }
  for (const isFw of [true,false]) {
    const wrap = el("div");
    vm.runInNewContext(slice("const failed = stv[1]", 'const acts = el("div", "fws-menu-actions"'),
      { el, wrap, isFw, stv:["", "PAUSED"], item:isFw ? {last_run_summary:summary} : {last_run_error:summary} });
    assert.equal(wrap.children[0].textContent,summary);
  }
});

test("orchestrator disclosure follows the thread action and toggles only the reply", () => {
  const action = el("button"), body = el("div", "orch-feed-body", "Details");
  const row = el("article", "orch-feed-output"), toolbar = el("button");
  row.classList.contains = name => name === row.className;
  action.hidden = false;
  row.append(action);
  action.append(body);
  body.closest = () => null;
  row.querySelector = () => body;
  const stream = { querySelector: () => null, querySelectorAll: () => [row] };
  const doc = { createElement: el, getElementById: id => id === "orchStream" ? stream : toolbar };
  vm.runInNewContext(slice('<script id="orchReplyDisclosure">', '</script>').replace(/^[^>]*>/, ""), {
    document: doc, window: {}, MutationObserver: class { observe() {} }
  });
  const [first, toggle, preview] = row.children;
  assert.equal(first, action);
  assert.equal(toggle.className, "reply-toggle");
  assert.equal(preview.hidden, true);
  toggle.click();
  assert.equal(body.hidden, true);
  assert.equal(preview.hidden, false);
  assert.equal(action.hidden, false);
  toggle.click();
  assert.equal(body.hidden, false);
});

test("hidden schedule editor fields stay hidden despite the flex layout", () => {
  const css = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/assets/styles/wave4-layout.css"), "utf8");
  assert.match(css, /\.fws-field\s*\{[^}]*display:\s*flex/);
  assert.match(css, /\.fws-field\[hidden\]\s*\{\s*display:\s*none;?\s*\}/);
  assert.ok(css.indexOf(".fws-field[hidden]") > css.indexOf(".fws-field {"), "hidden rule must follow the flex rule");
});

function scheduleEditor(fwsCall, demo = false) {
  const loaded = [], shown = [], toasts = [];
  const dlg = { fwsLoad: s => loaded.push(s), showModal: () => shown.push(1), querySelector: () => null };
  const ctx = { fwsCall, FWX_W4_DEMO: demo, fwsBuildDialog: () => dlg, setTimeout() {},
    fwsToast: (message, tone) => toasts.push([message, tone]) };
  const open = vm.runInNewContext(slice("function fwsShowDialog(", "function initSched()") + ";fwsOpenDialog", ctx);
  return { open, loaded, shown, toasts };
}
// The live row that Edit receives has no prompt and no monitor.
const liveRow = { id: "a/b", name: "Nightly", provider: "auto" };

test("Edit loads the full schedule by id, so the prompt never opens blank", async () => {
  const calls = [];
  const full = { ...liveRow, prompt: "Check services", monitor: { until: "clean" } };
  const editor = scheduleEditor(async (...args) => { calls.push(args); return { schedule: full }; });
  const opening = editor.open(liveRow);
  assert.equal(editor.shown.length, 0, "nothing is editable before the details arrive");
  await opening;
  assert.deepEqual(calls, [["GET", "/a%2Fb"]]);
  assert.deepEqual(editor.loaded, [full]);
  assert.equal(editor.shown.length, 1);
  assert.match(slice("const FWS = {", "}"), /api: "\/v1\/schedules"/);
  await editor.open(null);
  assert.equal(calls.length, 1, "a new schedule needs no read");
  assert.equal(editor.loaded.at(-1), null);
});

test("Edit stays closed when the details are missing, and only the last click opens", async () => {
  for (const fail of [async () => { throw Error("HTTP 503"); }, async () => ({ schedule: liveRow }), async () => ({})]) {
    const editor = scheduleEditor(fail);
    await editor.open(liveRow);
    assert.deepEqual([editor.loaded.length, editor.shown.length], [0, 0]);
    assert.match(editor.toasts[0][0], /Couldn't open the schedule/);
    assert.equal(editor.toasts[0][1], "bad");
  }
  const waiting = [];
  const editor = scheduleEditor((_, path) => new Promise(resolve => waiting.push(() =>
    resolve({ schedule: { id: path, prompt: path } }))));
  const first = editor.open({ id: "one" }), second = editor.open({ id: "two" });
  waiting[1](); await second;
  waiting[0](); await first;
  assert.deepEqual(editor.loaded.map(s => s.prompt), ["/two"]);
});

test("window focus syncs projects at most once per interval", () => {
  const listeners = {};
  let now = 1_000_000, syncs = 0;
  vm.runInNewContext(slice('window.addEventListener("DOMContentLoaded", syncProjects', 'window.addEventListener("online", syncProjects)'), {
    window: { addEventListener: (name, fn) => { listeners[name] = fn; } },
    syncProjects: () => { syncs += 1; }, Date: { now: () => now }
  });
  for (const [step, total] of [[0, 1], [10, 1], [4_989, 1], [1, 2], [100, 2]]) {
    now += step;
    listeners.focus();
    assert.equal(syncs, total);
  }
});
