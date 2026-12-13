"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../web/index.html"), "utf8");
const slice = (a,b) => html.slice(html.indexOf(a),html.indexOf(b,html.indexOf(a)));
function el(tag, className, textContent) {
  return { tag, className, textContent, dataset:{}, children:[], style:{}, classList:{toggle(){}},
    append(...items){ this.children.push(...items); }, appendChild(item){ this.append(item); },
    replaceChildren(...items){ this.children=items; }, get options(){ return this.children; },
    addEventListener(name,fn){ this[name]=fn; }, setAttribute(){}, close(){} };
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
  const open=vm.runInNewContext(slice("function openScheduleAsThread(", "function collectSubagentEntries(")+";openScheduleAsThread",context);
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
test("console and delegate labels default to the main thread",()=>{
  const label=vm.runInNewContext(slice("function fwsOutputLabel(", "function openScheduleActionMenu(")+";fwsOutputLabel");
  assert.equal(label({execution_mode:"console"}),"main-console");
  assert.equal(label({execution_mode:"delegate",target_thread_id:""}),"Delegate \u00b7 main-console");
});
test("native schedule editor sends console defaults and round-trips all modes",async()=>{
  const fields={}, calls=[];
  const ctx={document,el,$:()=>null,TextEncoder,clearTimeout(){},setTimeout(){},fwsBtn:()=>el("button"),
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
  assert.equal(calls[0][2].target_thread_id,"main-console");
  assert.equal(calls[0][2].cadence.interval_secs,3600);
  dialog.fwsLoad({...calls[0][2],id:"daily",execution_mode:"delegate",target_thread_id:"team"});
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
  assert.equal(calls[1][2].target_thread_id,"another");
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

test("Fleet keeps full native and T3 names, destinations and run summaries", () => {
  const name = "????".repeat(60), output = "destination".repeat(40), summary = (name + "\n").repeat(6);
  const list = el("div");
  const context = { el, document, CFG:{schedMax:10}, T3S:{}, FWX_W4_DEMO:true,
    $:()=>({querySelector:sel=>sel.endsWith("list") ? list : el("span")}),
    t3SchedLabel:()=>"daily", fwsCadenceLabel:()=>"daily", fwsOutputLabel:s=>s.output_thread,
    fwsEnabled:()=>false, fwsIsoFrom:()=>null, FWS:{nameMax:96} };
  const render = vm.runInNewContext(slice("function renderSched(st,", "/* ═════════ 7b.")+"renderSched",context);
  render({items:[{task_id:"t3",title:name,output_thread:output}]});
  const native = vm.runInNewContext(slice("const renderRow = (s) =>", "const validItems = items.filter")+"renderRow",context);
  for (const row of [list.children[0],native({id:"fw",name,output_thread:output})]) {
    const [title,sub] = row.children[0].children;
    assert.equal(title.textContent,name);
    assert.ok(sub.textContent.includes(output));
  }
  for (const isFw of [true,false]) {
    const wrap = el("div");
    vm.runInNewContext(slice("const summaryText = isFw", 'const acts = el("div", "fws-menu-actions"'),
      { el, wrap, isFw, item:isFw ? {last_run_summary:summary} : {last_run_error:summary} });
    assert.equal(wrap.children[0].textContent,summary);
  }
});

test("T3 schedules are read-only and distinguish unavailable from empty", () => {
  const list = el("div"), tag = el("span");
  const render = vm.runInNewContext(slice("const T3S = {", "/* ═════════ 7b.")+"renderSched", {
    el, CFG:{schedMax:10}, $:()=>({querySelector:sel=>sel.endsWith("list") ? list : tag})
  });
  render({available:true, mutations_supported:false, items:[{task_id:"one",schedule:{type:"once"}}]});
  assert.match(list.children[0].title,/Read-only.*T3 Code owns/);
  assert.equal(list.children[0].children[1].children.length,1);
  assert.ok(!html.includes("/api/t3-schedules/"));
  render({available:true, items:[]});
  assert.equal(tag.textContent,"0/0 enabled");
  render({available:false, status:"unavailable", items:[]});
  assert.equal(tag.textContent,"unavailable");
});

test("the complete live schedules script parses", () => {
  const scripts = [...html.matchAll(/<script\b[^>]*>([\s\S]*?)<\/script>/gi)]
    .filter(([, source]) => source.includes("function renderSched("));
  assert.equal(scripts.length, 1);
  assert.match(scripts[0][1], /function onLive\(/);
  new vm.Script(scripts[0][1], { filename: "web/index.html" });
});
