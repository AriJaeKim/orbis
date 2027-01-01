const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const { ORBIS_PACING_MODES } = require("./pacing_modes_fixture.cjs");
const path = require("node:path");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const read = file => fs.readFileSync(path.join(__dirname, "../web", file), "utf8");
const html = require("./support/web_page.cjs").dashboardPage().replaceAll("\r\n", "\n");
function section(a, b) {
  const start = html.indexOf(a), end = html.indexOf(b, start);
  assert.ok(start >= 0 && end > start, a);
  return html.slice(start, end);
}
const tick = () => new Promise(resolve => setImmediate(resolve));
const reply = (data, status = 200) => ({ ok: status < 400, status, json: async () => data });
function dom(t, source = "") {
  const { window } = new JSDOM(source, { url: "http://test.invalid", runScripts: "outside-only" });
  t.after(() => window.close());
  return window;
}

test("enabled accent labels and composited state badges reach 4.5 in both themes", () => {
  function ratio(a, b) {
    function luminance(hex) {
      const [r, g, b] = hex.slice(1).match(/../g).map(x => parseInt(x, 16) / 255)
        .map(c => c <= .04045 ? c / 12.92 : ((c + .055) / 1.055) ** 2.4);
      return .2126 * r + .7152 * g + .0722 * b;
    }
    const x = luminance(a), y = luminance(b);
    return (Math.max(x, y) + .05) / (Math.min(x, y) + .05);
  }
  const ink = new Function("themeObj", "contrastRatio", section("const pickOnColor", "const violet =") + "return accentInk;");
  for (const accent of ["#5a8dee", "#225ce0", "#8ab4f8", "#777777", "#757575", "#000000", "#eeeeee"]) {
    assert.ok(ratio(ink({ accent }, ratio), accent) >= 4.5, accent);
  }
  const css = read("assets/styles/visual-consistency-sweep.css");
  const colors = [...css.matchAll(/--status-(good|warning|info|danger): (#[a-f0-9]{6})/gi)];
  assert.equal(colors.length, 8);
  for (const [i, [, kind, ink]] of colors.entries()) {
    const tint = { good: [16,185,129], warning: [245,158,11], info: [56,189,248], danger: [230,65,80] }[kind];
    const base = i < 4 ? [24,28,36] : [240,244,249];
    const alpha = kind === "danger" ? .12 : .14;
    const fill = "#" + base.map((v,k) => Math.round(v*(1-alpha)+tint[k]*alpha).toString(16).padStart(2,"0")).join("");
    assert.ok(ratio(ink, fill) >= 4.5, kind + " on " + fill);
  }
});

test("narrow panes retain commands, Git metadata, project titles, Advanced and keyboard focus", () => {
  const css = read("assets/styles/visual-consistency-sweep.css");
  const wrap = css.slice(css.indexOf("#fwShBody .setting-row"), css.indexOf("#fwShBody .setting-row > .setting-desc"));
  for (const name of ["#fwShBody", ".orch-t3-meta", ".fw-proj-name", ".fw-chats-thread-meta", "#fleetWorktreesList"]) {
    assert.ok(wrap.includes(name));
  }
  assert.match(wrap, /min-width: 0;[\s\S]*overflow-wrap: anywhere/);
  for (const file of ["routing-rules-glass", "projects-overhaul", "wave4-layout"]) {
    assert.doesNotMatch(read("assets/styles/" + file + ".css"), /minmax\((290|300|340)px/);
  }
  assert.match(html, /column\.append\(adv\)/);
  assert.match(css, /#newAdvancedOverview \{[^}]*max-height: 35dvh/);
  assert.match(css, /#fwCmdInput:focus-visible \{[^}]*outline: 2px solid/);
  assert.match(html, /e.target === row && \(e.key === "Enter"/);
});

test("offline queue retains operation identity until acknowledgement and never redirects or auto-replays failures", async () => {
  const snapshot = { thread: "A", route: "project-1" }, calls = [], queue = [], sent = [];
  const gate = Promise.withResolvers();
  const window = { __fwComposerSnapshot: () => snapshot, __fwOrchDispatchPrompt: async (text, opts) => {
    calls.push(opts);
    if (calls.length === 1) return gate.promise;
    if (calls.length === 2) throw Error("lost");
    return { ok: true };
  }};
  vm.runInNewContext(section("function queueOfflinePrompt(message)", "function markEntryFlushed") +
    section("async function flushOfflineQueue()", "window.__fwFlushOfflinePrompts =") + "window.flush = flushOfflineQueue;", {
    window, offlineQueue: queue, flushingOffline: false, attachCancelButton() {}, renderOfflinePendingBubble() {},
    isConnectionOffline: () => false, markEntryFlushed: () => sent.push(true)
  });
  const item = window.__fwQueueOfflinePrompt("A");
  snapshot.thread = "B";
  await window.flush();
  snapshot.thread = "A";
  snapshot.route = "project-2";
  item.failed = "";
  await window.flush();
  assert.equal(calls.length, 0);
  snapshot.route = item.route;
  item.failed = "";
  const done = window.flush();
  await window.flush();
  assert.equal(calls.length, 1);
  assert.equal(sent.length, 0);
  assert.equal(queue[0], item);
  gate.resolve({ ok: false });
  await done;
  await window.flush();
  assert.equal(calls.length, 1);
  item.failed = "";
  await window.flush();
  assert.equal(queue.length, 1);
  assert.equal(sent.length, 0);
  item.failed = "";
  await window.flush();
  assert.ok(calls.every(c => c.promptId === item.id && c.queued));
  assert.equal(sent.length, 1);
  assert.equal(queue.length, 0);
});

test("reconnecting with a different Auto pick flushes once, but manual routing changes block delivery", async () => {
  const fields = { composerFamily: "Auto", composerModel: "Auto", composerEffort: "Auto", composerEnv: "local" };
  const offlineQueue = [], sent = [];
  let manual = false, pick = { family: "Codex", model: "first", effort: "low" };
  const window = { FW_AI_ROUTING: { pick: () => pick, isManualMode: () => manual },
    __fwOrchDispatchPrompt: async text => { sent.push(text); return { ok: true }; } };
  const ctx = { window, document: { documentElement: { getAttribute: () => "engineer" } },
    $: id => ({ value: fields[id] }), state: { attachments: [] }, offlineQueue, flushingOffline: false,
    isConnectionOffline: () => false, attachCancelButton() {}, renderOfflinePendingBubble() {}, markEntryFlushed() {} };
  vm.runInNewContext(section("function resolveComposerSelection()", "const DELEGATION_MODES") +
    section("window.__fwComposerSnapshot =", "window.__fwHasComposerAttachments =") +
    section("function queueOfflinePrompt(message)", "function markEntryFlushed") +
    section("async function flushOfflineQueue()", "window.__fwFlushOfflinePrompts ="), ctx);
  assert.equal(ctx.resolveComposerSelection().resolvedModel, "first");
  window.__fwQueueOfflinePrompt("send");
  pick = { family: "Claude", model: "second", effort: "high" };
  assert.equal(ctx.resolveComposerSelection().resolvedModel, "second");
  await ctx.flushOfflineQueue();
  assert.deepEqual(sent, ["send"]);
  assert.equal(offlineQueue.length, 0);
  const item = window.__fwQueueOfflinePrompt("hold");
  manual = true;
  await ctx.flushOfflineQueue();
  assert.match(item.failed, /routing/);
  const route = window.__fwComposerSnapshot().route;
  for (const field of ["composerFamily", "composerModel", "composerEffort"]) {
    fields[field] = "changed";
    assert.notEqual(window.__fwComposerSnapshot().route, route);
    fields[field] = "Auto";
  }
  assert.deepEqual(sent, ["send"]);
});

test("queued follow-up leaves unsent text intact and pauses after a failed turn", async () => {
  const draft = { value: "B" }, item = { id: "op", text: "A" }, bucket = { items: [item] };
  const gate = Promise.withResolvers();
  const ctx = { draft, bucket: () => bucket, currentKey: () => "a", delivering: new Set(),
    persist() {}, refresh() {}, toast() {}, takeItem() { bucket.items.pop(); },
    window: { __fwActiveChatThreadId: "a", __fwOrchDispatchPrompt(text, options) {
      assert.equal(text, "A");
      assert.equal(options.targetThreadId, "a");
      return gate.promise;
    }}};
  vm.runInNewContext(section("async function runFollowUp(key, item)", "// Detached turns run outside"), ctx);
  const done = ctx.runFollowUp("a", item);
  assert.equal(bucket.items[0], item);
  gate.resolve({ ok: false });
  await done;
  assert.equal(bucket.items[0], item);
  assert.equal(bucket.paused, true);
  assert.equal(draft.value, "B");
});

for (const change of ["edit", "same text new revision", "attachments", "thread", "route", "failure"]) {
  test("Clarify ignores obsolete completion after " + change, async t => {
    const w = dom(t, '<form id="orchForm"><textarea id="orchDraft">A</textarea></form><div id="orchStream"></div><i id="orchClarify" aria-checked="true"></i>');
    const gate = Promise.withResolvers();
    const snap = { attachments: [], thread: "a" };
    w.__fwComposerSnapshot = () => ({ ...snap });
    const notices = [];
    w.showToast = text => notices.push(text);
    let calls = 0, submitted = 0;
    w.fetch = () => { ++calls; return gate.promise; };
    const script = read("assets/clarify_flow.js").replace('await import("./generated/v1-routes.js")', '({ V1_ROUTES: { postClarify: "/test" } })');
    w.eval(script);
    w.orchForm.addEventListener("submit", e => { e.preventDefault(); ++submitted; });
    w.orchForm.requestSubmit();
    w.orchForm.requestSubmit();
    if (change === "attachments") snap.attachments = [{}];
    else if (change === "thread") snap.thread = "b";
    else if (change === "route") snap.route = "changed";
    else {
      w.orchDraft.value = change === "same text new revision" ? "A" : "B";
      w.orchDraft.dispatchEvent(new w.Event("input"));
    }
    gate.resolve(reply({ ok: true, questions: ["Question?"] }, change === "failure" ? 503 : 200));
    await tick();
    assert.equal(calls, 1);
    assert.equal(submitted, 0);
    assert.ok(notices.some(text => /review and resend/.test(text)));
    assert.equal(w.orchStream.children.length, 0);
    assert.equal(w.orchDraft.value, ["edit","failure"].includes(change) ? "B" : "A");
  });
}

test("conflict copy preserves edits made while POST is outstanding", async () => {
  const local = { id: "a", revision: 1, name: "A", goal: "first" };
  const remote = { ...local, revision: 2, goal: "remote" };
  const gate = Promise.withResolvers(), writes = [], rendered = [];
  const ctx = { projects: [local], isConnected: () => true, dirty: new Set(["a"]), snapshots: new Map(),
    roots: [], activeProjectId: "a", projectRecord: p => p, window: {}, pending: Promise.resolve(),
    cacheProjects() {}, crypto: { randomUUID: () => "copy" }, renderAll() {},
    renderPrompter(project) { rendered.push([project.id, project.goal]); },
    async requestProject(method, id, data) {
      if (method === "GET") return { projects: [remote] };
      writes.push([method, id, data.goal]);
      if (method === "POST") await gate.promise;
      return { project: { revision: method === "POST" ? 1 : 2 } };
    }};
  vm.runInNewContext(section("const isDemoMode", "function loadProjects()") +
    section("function serialize(job)", "async function addProject(raw)"), ctx);
  const sync = ctx.syncProjects();
  await tick();
  local.goal = "second";
  ctx.saveProjects();
  gate.resolve();
  await sync;
  await ctx.pending;
  assert.deepEqual(rendered, [["proj-copy", "second"]]);
  assert.deepEqual(writes, [["POST","","first"], ["PATCH","proj-copy","second"]]);
  assert.equal(ctx.projects.find(p => p.id === "proj-copy").goal, "second");
  assert.equal(ctx.projects.find(p => p.id === "a").goal, "remote");
  assert.equal(ctx.dirty.size, 0);
});

function providerPage(t) {
  const w = dom(t, '<textarea id="orchDraft"></textarea>');
  w.ORBIS_PACING_MODES = ORBIS_PACING_MODES;
  w.eval(require("./support/web_page.cjs").bundle("w4-controls-suite.js"));
  const click = label => [...w.document.querySelectorAll("button")].find(b => b.textContent === label).click();
  return { w, api: w.FW_WAVE4_CONTROLS, click };
}

test("the install dialog and copy confirmation follow the dashboard palette", async t => {
  const { w, api, click } = providerPage(t);
  const doc = w.document;
  doc.head.appendChild(doc.createElement("style")).textContent = read("assets/bundles/dashboard/01.css");
  w.navigator.clipboard = { writeText: async () => {} };
  doc.body.append(api.createInstallScriptControl("codex"));
  click("View Update / Install Script");
  click("Copy Script");
  await tick();
  const dialog = doc.querySelector('[role="dialog"]');
  const status = dialog.querySelector('[aria-live="polite"]');
  assert.equal(status.textContent, "Script copied.");
  for (const theme of ["light", "dark"]) {
    doc.documentElement.dataset.theme = theme;
    const palette = w.getComputedStyle(doc.documentElement);
    // jsdom keeps var() references in computed colors.
    const resolve = value => value.replace(/var\((--[\w-]+)\)/g, (_, name) => palette.getPropertyValue(name));
    assert.equal(resolve(w.getComputedStyle(dialog).background), palette.getPropertyValue("--bg-card"));
    assert.equal(resolve(w.getComputedStyle(dialog).color), palette.getPropertyValue("--ink"));
    assert.equal(resolve(w.getComputedStyle(status).color), palette.getPropertyValue("--ok"));
  }
});

test("PowerShell scripts isolate native exit codes and stop on install or verification failures", t => {
  const { spawnSync } = require("node:child_process");
  const windows = process.platform === "win32";
  const shell = windows ? "powershell.exe" : "pwsh";
  const { api } = providerPage(t);
  const dir = fs.mkdtempSync(path.join(require("node:os").tmpdir(), "orbis-provider-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  function execute(provider, setup = "") {
    // Only the native stubs are on PATH. Never run the developer's installer.
    const script = ["$env:PATH = $PWD.Path", setup, ...api.buildInstallScript(provider, "ps")].join("\n");
    return spawnSync(shell, ["-NoProfile", "-NonInteractive", "-Command", script],
      { cwd: dir, encoding: "utf8", windowsHide: true, timeout: 15000 });
  }
  for (const [install, verify] of [[17, 0], [0, 23], [0, 0]]) {
    for (const [name, code] of [["npm", install], ["codex", verify]]) {
      const stub = windows ? `@echo off\r\necho stub-${name}\r\nexit /b ${code}\r\n` : `#!/bin/sh\necho stub-${name}\nexit ${code}\n`;
      fs.writeFileSync(path.join(dir, name + ".cmd"), stub, { mode: 0o755 });
    }
    const run = execute("codex");
    if (!windows && run.error?.code === "ENOENT") return t.skip("PowerShell unavailable");
    assert.ifError(run.error);
    assert.match(run.stdout, /stub-npm/);
    assert.equal(run.stdout.includes("stub-codex"), install === 0);
    assert.equal(run.status === 0, !install && !verify, run.stderr);
    if (install || verify) assert.ok(run.stderr.includes("exit " + (install || verify)), run.stderr);
    assert.equal(run.stdout.includes("Done."), !install && !verify);
  }

  // A PowerShell shim can return normally while a native child leaves a failure code.
  for (const code of [31, "$null"]) {
    const run = execute("claude", `
      $global:LASTEXITCODE = 91
      function offline { throw 'Unexpected download' }
      Set-Alias irm offline
      function claude {
        Write-Output "claude $args prior=$global:LASTEXITCODE"
        if ($args[0] -eq 'update') { $global:LASTEXITCODE = ${code} }
        else { $global:LASTEXITCODE = $null }
      }
    `);
    assert.ifError(run.error);
    assert.match(run.stdout, /claude update prior=0/);
    assert.equal(run.stdout.includes("claude --version prior=0"), code === "$null");
    assert.equal(run.status === 0, code === "$null", run.stderr);
    if (code === 31) assert.match(run.stderr, /exit 31/);
    assert.equal(run.stdout.includes("Done."), code === "$null");
  }
});

test("provider scripts and AI prompts follow the selected shell under Restricted PowerShell", t => {
  const { w, api, click } = providerPage(t);
  const draft = w.document.getElementById("orchDraft");
  for (const [id, pkg] of [["codex", "@openai/codex"], ["gemini", "@google/gemini-cli"]]) {
    const control = api.createInstallScriptControl(id);
    w.document.body.append(control);
    click("Windows");
    for (const platform of ["ps", "sh"]) {
      const ps = platform === "ps";
      const suffix = ps ? ".cmd" : "";
      const install = `npm${suffix} install -g ${pkg}@latest`;
      const verify = `${id}${suffix} --version`;
      const lines = api.buildInstallScript(id, platform);
      assert.ok(lines.includes(install));
      assert.ok(lines.includes(verify));
      const script = lines.join("\n");
      if (ps) {
        assert.match(script, /Get-Command npm\.cmd /);
        assert.doesNotMatch(script, /\b(?:npm|codex|gemini) /);
        assert.ok(script.includes(`powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\\update-or-install-${id}.ps1`));
        assert.equal(control.querySelector("code").textContent, install);
      } else {
        assert.match(script, /command -v npm /);
        assert.doesNotMatch(script, /\.cmd|powershell\.exe/);
      }
      click("View Update / Install Script");
      if (!ps) click("Bash (.sh)");
      assert.equal([...w.document.querySelectorAll(".fw4-lt")].map(el => el.textContent).join("\n"), script);
      click("Ask AI to Install / Update");
      assert.ok(draft.value.includes(install));
      assert.ok(draft.value.includes(verify));
      draft.value = "";
    }
    control.remove();
  }
});

test("pace controls preserve fractional values, serialize field patches and invalidate obsolete saves", async t => {
  const w = dom(t), jobs = new Map(), writes = [], gate = Promise.withResolvers();
  let seq = 0;
  const ctx = { window: { ORBIS_PACING_MODES }, root: w, isObj: v => !!v && typeof v === "object", isDemo: () => false, hashBase36: () => "id",
    ensureStyle() {}, describeResult: () => "Saved", clearTimeout: id => jobs.delete(id),
    setTimeout: fn => { jobs.set(++seq, fn); return seq; },
    postToggles: async payload => {
      writes.push({ ...payload.provider_pacing.codex });
      if (writes.length === 1) await gate.promise;
      return { ok: true, toggles: payload };
    }};
  vm.runInNewContext(section("function h(tag, attrs, kids)", "var STYLE_ID") +
    section("var PACING_PROVIDERS =", "var INSTALL ="), ctx);
  const view = ctx.mountProviderPacing(w.document.body, { codex: { mode: "slow", reserve_5h_pct: 75.5, hard_cap_pct: 85, max_streams: 2 } });
  assert.equal(view.getValue().codex.mode, "slow");
  const input = suffix => w.document.getElementById("fw4-pc-codex-id-" + suffix);
  assert.equal(input("r").value, "75.5");
  assert.equal(input("c").value, "85");
  const edit = (key, n) => { input(key).value = n; input(key).dispatchEvent(new w.Event("input")); };
  const flush = async () => { for (const fn of jobs.values()) fn(); jobs.clear(); await tick(); };
  edit("s", "3");
  await flush();
  edit("s", "4");
  await flush();
  assert.deepEqual(writes, [{ max_streams: 3 }]);
  gate.resolve();
  await tick();
  assert.deepEqual(writes[1], { max_streams: 4 });
  edit("c", "88");
  edit("c", "");
  await flush();
  assert.equal(writes.length, 2);
  assert.match(w.document.body.textContent, /Not saved/);
});

test("pace controls allow unrelated edits with a saved stream cap > 64 and render saved/registered custom keys", async t => {
  const w = dom(t), jobs = new Map(), writes = [];
  let seq = 0;
  const ctx = { window: { ORBIS_PACING_MODES }, root: w, isObj: v => !!v && typeof v === "object" && !Array.isArray(v), isDemo: () => false, hashBase36: () => "id",
    ensureStyle() {}, describeResult: () => "Saved", clearTimeout: id => jobs.delete(id),
    setTimeout: fn => { jobs.set(++seq, fn); return seq; },
    postToggles: async payload => {
      writes.push(JSON.parse(JSON.stringify(payload.provider_pacing)));
      return { ok: true, toggles: payload };
    }};
  vm.runInNewContext(section("function h(tag, attrs, kids)", "var STYLE_ID") +
    section("var PACING_PROVIDERS =", "var INSTALL ="), ctx);
  const view = ctx.mountProviderPacing(
    w.document.body,
    {
      codex: { mode: "slow", reserve_5h_pct: 80, hard_cap_pct: 95, max_streams: 65 },
      openrouter: { mode: "burn", reserve_5h_pct: 70, hard_cap_pct: 90, max_streams: 3 },
    },
    null,
    null,
    ["local_vllm"],
  );
  // Both saved custom key ("openrouter") and registered key ("local_vllm") are rendered alongside defaults.
  assert.ok(w.document.querySelector('[data-provider="openrouter"]'), "saved custom provider card rendered");
  assert.ok(w.document.querySelector('[data-provider="local_vllm"]'), "registered provider card rendered");
  assert.equal(view.getValue().openrouter.mode, "burn");

  const input = (prov, suffix) => w.document.getElementById("fw4-pc-" + prov + "-id-" + suffix);
  const edit = (prov, key, n) => { input(prov, key).value = n; input(prov, key).dispatchEvent(new w.Event("input")); };
  const flush = async () => { for (const fn of jobs.values()) fn(); jobs.clear(); await tick(); };

  // Editing reserve_5h_pct on codex succeeds despite saved max_streams === 65, sending sparse patch.
  edit("codex", "r", "77");
  await flush();
  assert.deepEqual(writes[0], { codex: { reserve_5h_pct: 77 } });

  // Editing max_streams itself to 66 is still rejected.
  edit("codex", "s", "66");
  await flush();
  assert.equal(writes.length, 1, "out-of-range edit to max_streams is blocked");

  // Editing the custom key persists under its own key.
  edit("openrouter", "c", "92");
  await flush();
  assert.deepEqual(writes[1], { openrouter: { hard_cap_pct: 92 } });
});

test("initPacing normalizes keyed BTreeMap and array payloads from GET /v1/providers", async t => {
  for (const [label, provPayload, expected] of [
    [
      "registry map",
      {
        schema_version: 1,
        providers: {
          local_vllm: { id: "local_vllm", schema_version: 1, enabled: true },
          antigravity: { id: "antigravity", schema_version: 1, enabled: true },
          fallback_key: { schema_version: 1, enabled: true },
        },
      },
      ["local_vllm", "fallback_key"],
    ],
    [
      "array payload",
      { providers: [{ id: "array_prov" }, { provider_id: "legacy_prov" }, { id: "antigravity" }] },
      ["array_prov", "legacy_prov"],
    ],
  ]) {
    const w = dom(t, '<div class="pro-only"><div id="paceGoal"></div></div>');
    const mounted = [];
    const initSrc = section("async function initPacing()", "/* ═════════ 6. QUICK CONNECT")
      .replace('await import("./assets/generated/v1-routes.js")', '({ V1_ROUTES: { getProviders: "/v1/providers" } })');
    const ctx = {
      window: w,
      document: w.document,
      $: id => w.document.getElementById(id),
      el: (tag, cls, txt) => {
        const node = w.document.createElement(tag);
        if (cls) node.className = cls;
        if (txt != null) node.textContent = txt;
        return node;
      },
      FWX_W4_DEMO: false,
      W4: {
        mountProviderPacing(host, initial, onSave, resetBurn, registeredIds) {
          mounted.push({ initial, registeredIds });
          return { updateResetBurn() {} };
        },
      },
      fetch: async url => {
        if (url === "/v1/toggles") return reply({ ok: true, toggles: { provider_pacing: { codex: { mode: "slow" } } } });
        if (url === "/v1/pacing") return reply({ ok: true, pacing: {} });
        if (url === "/v1/providers") return reply(provPayload);
        throw new Error("unexpected url: " + url);
      },
    };
    vm.runInNewContext(initSrc + "; this.initPacing = initPacing;", ctx);
    await ctx.initPacing();
    assert.equal(mounted.length, 1, label);
    assert.deepEqual([...mounted[0].registeredIds], expected, label);
  }
});

test("Safety asks before deleting and guards against a second activation across rerenders", async t => {
  const w = dom(t), document = w.document, gate = Promise.withResolvers();
  let allowed = false, count = 0;
  const panel = require("../web/assets/safety_hooks_panel.js").mount({
    document, autoLoad: false, confirm: msg => { assert.match(msg, /Timer A/); return allowed; },
    fetch: async (url, opts) => {
      if (opts.method === "DELETE") { ++count; return gate.promise; }
      return reply({ hook_timers: [{ id: "1", name: "Timer A", command: "x".repeat(200) }] });
    }
  });
  await panel.refreshAll();
  const remove = () => document.querySelector(".sh-danger");
  remove().click();
  await tick();
  assert.equal(count, 0);
  allowed = true;
  remove().click();
  panel.selectTab("hooks");
  assert.equal(remove().disabled, true);
  remove().click();
  await tick();
  assert.equal(count, 1);
  gate.resolve(reply({ error: "busy" }, 409));
  await tick();
  assert.equal(remove().disabled, false);
  assert.match(document.getElementById("fwShStatus").textContent, /Timer A.*busy/);
});

test("memory creation is exclusive, edits across Save, tab and refresh keep their SHA", async t => {
  const w = dom(t), document = w.document, gate = Promise.withResolvers(), writes = [];
  const panel = require("../web/assets/safety_hooks_panel.js").mount({
    document, autoLoad: false, fetch: async (url, opts) => {
      if (opts.method === "PUT") { writes.push(JSON.parse(opts.body)); return gate.promise; }
      return reply({ memory_files: [] });
    }
  });
  await panel.refreshAll();
  panel.selectTab("memory");
  const text = () => document.querySelector("#fwShBody textarea");
  const edit = value => { text().value = value; text().dispatchEvent(new w.Event("input")); };
  edit("first");
  text().form.requestSubmit();
  edit("second");
  panel.selectTab("hooks");
  await panel.refreshAll();
  panel.selectTab("memory");
  assert.equal(text().value, "second");
  gate.resolve(reply({ memory_file: { slot_key: "global__shared", content: "first", sha256: "abc" } }));
  await tick();
  assert.equal(text().value, "second");
  text().form.requestSubmit();
  assert.deepEqual(writes, [{ content: "first", create_only: true }, { content: "second", expected_sha256: "abc" }]);
});

test("Mesh discards pre-save reads, unwraps fallback toggles and rejects false success", async () => {
  const gate = Promise.withResolvers(), ctx = { window: {}, render() {} };
  const sharing = rag => ({ local_llms: true, rag, skills: true, services: true, updates: true, schedules: true });
  ctx.fetch = async (url, opts) => opts.method === "PATCH" ? reply({ ok: true, toggles: { fleet_sharing: sharing(false) } }) : gate.promise;
  vm.runInNewContext(section('const MOUNT_ID = "fwFleetMeshMount"', "function createToggleSwitch") +
    "state.confirmed = true; this.mesh = state;", ctx);
  const stale = ctx.refreshMesh();
  await ctx.patchSharing({}, s => s.rag = false);
  gate.resolve(reply({ peers: [], fleet_sharing: sharing(true) }));
  await stale;
  assert.equal(ctx.mesh.sharing.rag, false);
  ctx.fetch = async () => reply({ ok: false });
  await ctx.patchSharing({}, s => s.rag = true);
  assert.equal(ctx.mesh.sharing.rag, false);
  assert.ok(ctx.mesh.error);
  ctx.fetch = async url => url.endsWith("peers") ? reply({}, 404) : reply({ toggles: { fleet_sharing: sharing(false) } });
  await ctx.refreshMesh();
  assert.equal(ctx.mesh.confirmed, true);
  assert.equal(ctx.mesh.sharing.rag, false);
  ctx.fetch = async () => reply({}, 503);
  await ctx.refreshMesh();
  assert.equal(ctx.mesh.confirmed, false);
});

test("Monitor polls only while active, stops on exit and catches up once", async t => {
  const w = dom(t, "<section></section>");
  let ticks = 0, timers = 0;
  w.fwVisibleInterval = () => ++timers;
  w.fwStopInterval = () => --timers;
  Object.defineProperty(w.document, "hidden", { value: false });
  w.eval(read("assets/monitor_visibility_gate.js"));
  const host = w.document.querySelector("section");
  const stop = w.FwMonitorVisibilityGate.watchPanel(host, () => ticks++, 1000);
  assert.equal(ticks, 0);
  host.className = "is-active";
  await tick();
  host.classList.add("extra");
  await tick();
  assert.equal(timers, 1);
  assert.equal(ticks, 1);
  host.className = "";
  await tick();
  assert.equal(timers, 0);
  host.className = "is-active";
  await tick();
  assert.equal(ticks, 2);
  stop();
  assert.equal(timers, 0);
});

test("Ad-Hoc subscribers share in-flight and fresh reads but invalidate on mutation", async () => {
  let calls = 0;
  const ctx = { window: { __fwAdhocFetchEpoch: 1 }, fwTimedRequest: (_, run) => run(),
    fetch: async () => reply({ threads: [++calls] }) };
  vm.runInNewContext(section("let adhocSnapshot;", "function fwAfterPaint"), ctx);
  const first = ctx.fwReadAdhoc();
  assert.equal(ctx.fwReadAdhoc(), first);
  await first;
  assert.equal(ctx.fwReadAdhoc(), first);
  ++ctx.window.__fwAdhocFetchEpoch;
  assert.deepEqual((await ctx.fwReadAdhoc()).threads, [2]);
  assert.deepEqual((await ctx.fwReadAdhoc(true)).threads, [3]);
});

test("provider telemetry distinguishes first failure, known empty, hidden and cached", t => {
  const w = dom(t, '<span id="overviewProvidersCount"></span><div id="overviewProvidersGrid"></div>');
  let retries = 0;
  const ctx = { document: w.document, $: id => w.document.getElementById(id), fwDemoActive: () => false,
    liveData: null, liveFetchErr: null, liveUsingCachedSnapshot: false, liveLastOkMs: 10,
    formatCachedAgeLabel: () => "Cached 10s ago", state: { providers: [] }, fetchLive: () => retries++ };
  vm.runInNewContext(section("function renderOverviewProviders()", "const isPro = isProLikeMode") + "}", ctx);
  ctx.renderOverviewProviders();
  assert.match(w.overviewProvidersCount.textContent, /Connecting/);
  ctx.liveFetchErr = "503";
  ctx.renderOverviewProviders();
  assert.match(w.overviewProvidersGrid.textContent, /unavailable/i);
  w.overviewProvidersGrid.querySelector("button").click();
  assert.equal(retries, 1);
  ctx.liveFetchErr = null;
  ctx.liveData = {};
  ctx.renderOverviewProviders();
  assert.match(w.overviewProvidersCount.textContent, /None configured/);
  ctx.state.providers.push({ enabledOnOverview: false });
  ctx.renderOverviewProviders();
  assert.match(w.overviewProvidersCount.textContent, /All hidden/);
  ctx.liveFetchErr = "503";
  ctx.renderOverviewProviders();
  assert.match(w.overviewProvidersCount.textContent, /Cached 10s ago/);
});

test("queued steer with a missing turn ID creates no waiting entry", () => {
  let entries = 0;
  const ctx = { window: { __fwWorkingTurn: {} }, demo: false, addEntry() { entries++; }, STEER_STATE_WAITING: "waiting" };
  vm.runInNewContext(section("function steerActiveTurn(", "window.__fwOrchSteer ="), ctx);
  assert.equal(ctx.steerActiveTurn("keep queued", "op"), false);
  assert.equal(entries, 0);
});

test("a lost steer response tracks the operation without enqueuing an extra prompt", async () => {
  const tracked = [], submitted = [], fallback = [];
  const window = {
    __fwWorkingTurn: { promptId: "run", threadId: "a" },
    __fwSteerQueue: { trackSteer: (...args) => tracked.push(args), addFollowUp: (...args) => fallback.push(args) }
  };
  const ctx = {
    window, demo: false, addEntry: () => ({}), STEER_STATE_WAITING: "waiting", STEER_STATE_UNSENT: "unsent",
    fetch: async (url, options) => { submitted.push(JSON.parse(options.body)); throw new Error("connection dropped"); }
  };
  vm.runInNewContext(section("function steerActiveTurn(", "window.__fwOrchSteer ="), ctx);
  await ctx.steerActiveTurn("once", "queued_request");
  assert.deepEqual(submitted, [{ prompt_id: "run", message: "once", requestId: "queued_request" }]);
  assert.deepEqual(tracked, [["run","a","queued_request"]]);
  assert.equal(fallback.length, 0);
});

test("desktop navigation stacks when either side would collide and recenters when it fits", () => {
  const toggles = [], inner = { clientWidth: 788, classList: { toggle: (name, state) => toggles.push([name, state]) } };
  const brand = { scrollWidth: 310, children: [150, 0, 152].map(width => ({ getBoundingClientRect: () => ({ width }) })) };
  const header = { querySelector: q => ({
    ".header-inner": inner, ".brand": brand,
    ".desktop-nav": { scrollWidth: 367 }, ".header-controls": { scrollWidth: 135 }
  }[q]), getBoundingClientRect: () => ({ height: 0 }) };
  const ctx = { document: { querySelector: () => header, body: { classList: { contains: () => false } } },
    window: { innerWidth: 1024 }, getComputedStyle: el => ({ columnGap: el === brand ? "8px" : "normal", paddingLeft: "16px", paddingRight: "16px" }) };
  vm.runInNewContext(section("function syncDesktopHeaderClearance()", "\n  syncDesktopHeaderClearance();"), ctx);
  ctx.syncDesktopHeaderClearance();
  brand.scrollWidth = 152;
  inner.clientWidth = 1018;
  ctx.syncDesktopHeaderClearance();
  inner.clientWidth = 1019;
  ctx.syncDesktopHeaderClearance();
  assert.deepEqual(toggles, [["fw-stack-nav",true], ["fw-stack-nav",true], ["fw-stack-nav",false]]);
});

test("unsupported usage levers are unavailable and send no mutations", t => {
  const w = dom(t, '<div id="usageEffLeversList">' + '<button data-usage-lever="opt"></button>'.repeat(6) +
    '</div><span id="usageEffActiveTag"></span>');
  w.eval(section("(function initUsageEffLevers()", "// Place the disclosure"));
  assert.equal(w.document.querySelectorAll("button:disabled").length, 6);
  assert.equal(w.usageEffActiveTag.textContent, "Unavailable");
});

function modalFixture(t) {
  const w = dom(t, '<dialog id="orchPageOverlay" open><aside id="fwChatsSidebar" class="is-open"></aside>' +
    '<div id="pane"><button>Close</button><input></div></dialog>');
  // jsdom does not implement the browser top layer. Both dialogs in this fixture are modal.
  const select = w.document.querySelectorAll.bind(w.document);
  w.document.querySelectorAll = selector => select(selector === "dialog:modal" ? "dialog[open]" : selector);
  w.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
  w.HTMLDialogElement.prototype.close = function () { this.open = false; };
  w.HTMLElement.prototype.scrollIntoView = () => {};
  w.__fwCloseLeftDrawer = () => w.fwChatsSidebar.classList.remove("is-open");
  w.eval(read("assets/webview_quick_wins.js"));
  w.eval(read("assets/slash_score.js"));
  w.eval(read("assets/command_palette.js"));
  w.press = (target, key, opts) => target.dispatchEvent(new w.KeyboardEvent("keydown",
    { key, bubbles: true, cancelable: true, ...opts }));
  return w;
}

test("Escape reaches a control inside a modal before the drawer or native cancellation", t => {
  const w = modalFixture(t);
  w.pane.innerHTML = "<header><button>Close</button></header><input>";
  w.pane.querySelector("button").onclick = () => { w.pane.hidden = true; };
  w.eval(section("pane.onkeydown = event =>", "input.oninput ="));
  assert.equal(w.press(w.pane.querySelector("input"), "Escape"), false);
  assert.equal(w.pane.hidden, true);
  assert.equal(w.fwChatsSidebar.classList.contains("is-open"), true);
  assert.equal(w.press(w.fwChatsSidebar, "Escape"), false);
  assert.equal(w.fwChatsSidebar.classList.contains("is-open"), false);
  assert.equal(w.press(w.orchPageOverlay, "Escape"), true);
});

test("palette over an open chat drawer owns Escape and leaves the underlying modal untouched", t => {
  const w = modalFixture(t);
  w.press(w.orchPageOverlay, "k", { ctrlKey: true });
  assert.equal(w.fwCmdPalette.open, true);
  assert.equal(w.fwCmdPalette.querySelector('[role="dialog"]'), null);
  assert.equal(w.fwCmdPalette.getAttribute("aria-label"), "Command palette");
  assert.equal(w.__fwLayerOccluded(w.fwChatsSidebar), true);
  assert.equal(w.press(w.fwCmdInput, "Escape"), false);
  assert.equal(w.fwCmdPalette.open, false);
  assert.equal(w.orchPageOverlay.open, true);
  assert.equal(w.fwChatsSidebar.classList.contains("is-open"), true);
});

test("late interactive Ops load mounts immediately with the visibility gate installed first", t => {
  const gate = html.indexOf('<script defer src="assets/monitor_visibility_gate.js">');
  assert.ok(gate >= 0 && gate < html.indexOf('<script defer src="assets/ops_panels.js">'));
  const w = dom(t, '<section id="tab-monitor"></section>');
  Object.defineProperty(w.document, "readyState", { value: "interactive" });
  let watched = 0;
  w.FwMonitorVisibilityGate = { watchPanel() { ++watched; } };
  w.eval(read("assets/ops_panels.js"));
  assert.equal(watched, 1);
  assert.ok(w.document.getElementById("fwOpsPanels"));
});

test("pending and declined script and memory confirmations do not run or replace edits", async t => {
  const w = dom(t), calls = [], prompts = [];
  const panel = require("../web/assets/safety_hooks_panel.js").mount({
    document: w.document, autoLoad: false,
    confirm: () => { const gate = Promise.withResolvers(); prompts.push(gate); return gate.promise; },
    fetch: async url => {
      if (/run$|memory-files\//.test(url)) calls.push(url);
      return reply({ scripts: [{ id: "x", permissions: { policy: "confirm" }, updated_at_ms: 7 }],
        memory_files: [{ slot_key: "old" }] });
    }
  });
  await panel.refreshAll();
  const click = label => [...w.document.querySelectorAll("#fwShBody button")].find(b => b.textContent === label).click();
  panel.selectTab("scripts");
  click("Run");
  panel.selectTab("memory");
  const text = w.document.querySelector("#fwShBody textarea");
  text.value = "draft";
  text.dispatchEvent(new w.Event("input"));
  click("Edit");
  await tick();
  assert.equal(prompts.length, 2);
  assert.deepEqual(calls, []);
  prompts.forEach(gate => gate.resolve(false));
  await tick();
  assert.deepEqual(calls, []);
  assert.equal(text.value, "draft");
});

for (const [status, code, closed] of [[404, "secret_request_not_found", true],
  [409, "secret_request_not_pending", true], [409, "other_conflict", false], [503, "unavailable", false]]) {
  test("secret cancellation handles " + code, async t => {
    const w = dom(t);
    Object.defineProperty(w.document, "hidden", { value: false });
    w.fetch = async url => url === "/pending" ? reply({ pending: [{ request_id: "example" }] }) :
      reply({ error: { code } }, status);
    w.eval(read("assets/t3_visuals_and_secrets.js").replaceAll('await import("./generated/v1-routes.js")',
      '({ V1_ROUTES: { getSecretsPending: "/pending", postSecretsIdCancel: "/cancel/{id}" } })'));
    await w.__fwPollPendingSecrets();
    assert.equal(await w.__fwOpenSecretModal("example"), true);
    const modal = w.fwSecretPromptBackdrop;
    [...modal.querySelectorAll("button")].find(b => b.textContent === "Cancel").click();
    await tick();
    assert.equal(modal.classList.contains("is-open"), !closed);
    if (!closed) assert.match(modal.textContent, /Retry Cancel/);
  });
}
