/* Safety and hooks use the live daemon. Render untrusted values via DOM text only. */
(function () {
  "use strict";
  const domHelpers = typeof require === "function" ? require("./dom_helpers.js") : null, PANEL_ID = "fwSafetyHooksLivePanel";
  const SECTIONS = [
    { key: "hooks", label: "Hook Timers" }, { key: "scripts", label: "Custom Scripts" }, { key: "memory", label: "Memory Files" },
    { key: "policy", label: "File Policy" }, { key: "requests", label: "Feature Requests" }, { key: "toggles", label: "Safety Toggles" },
  ];
  const defItem = (key, group, label) => Object.freeze({ key, group, label });
  const SAFETY_TOGGLE_DEFS = Object.freeze([
    defItem("protected_path_overlay_and_diff_gate", "safety_guardrails", "Protected-path overlay & AST diff gate"),
    defItem("signed_junit_merge_receipts", "safety_guardrails", "Runner-signed JUnit merge receipts"),
    defItem("claude_ml_context_isolation", "safety_guardrails", "Claude ML-context isolation"),
    defItem("commit_reveal_blind_review_receipts", "safety_guardrails", "Commit-reveal blind review receipts"),
    defItem("mutation_and_drift_canaries", "safety_guardrails", "Mutation spot-checks & drift canaries"),
    defItem("auto_dispatch_feature_requests", "root", "Auto-dispatch feature requests"),
    defItem("oss_reuse_check", "root", "OSS reuse check"),
  ]);
  let v1Routes = globalThis.V1_ROUTES || null;
  async function togglesRoute() {
    if (!v1Routes) v1Routes = (await import("./generated/v1-routes.js")).V1_ROUTES;
    return v1Routes.getToggles;
  }
  function ensureSafetyTogglesHub() {
    if (globalThis.__fwSafetyTogglesHub) return globalThis.__fwSafetyTogglesHub;
    const subs = new Set();
    let snapshot = null;
    const hub = {
      getSnapshot: () => snapshot ? JSON.parse(JSON.stringify(snapshot)) : null,
      publish(raw, source) {
        const t = raw && typeof raw === "object" && "toggles" in raw ? raw.toggles : raw;
        if (!t || typeof t !== "object" || !t.safety_guardrails || typeof t.safety_guardrails !== "object") return null;
        const sg = {};
        for (const d of SAFETY_TOGGLE_DEFS) if (d.group === "safety_guardrails" && typeof t.safety_guardrails[d.key] === "boolean") sg[d.key] = t.safety_guardrails[d.key];
        if (!Object.keys(sg).length) return null;
        snapshot = {
          safety_guardrails: Object.assign({}, snapshot?.safety_guardrails || {}, sg),
          auto_dispatch_feature_requests: typeof t.auto_dispatch_feature_requests === "boolean" ? t.auto_dispatch_feature_requests : (snapshot?.auto_dispatch_feature_requests ?? null),
          oss_reuse_check: typeof t.oss_reuse_check === "boolean" ? t.oss_reuse_check : (snapshot?.oss_reuse_check ?? null),
        };
        const copy = hub.getSnapshot();
        subs.forEach(fn => { try { fn(copy, source); } catch (_) {} });
        return copy;
      },
      subscribe(fn) {
        subs.add(fn);
        if (snapshot) { try { fn(hub.getSnapshot(), "init"); } catch (_) {} }
        return () => subs.delete(fn);
      },
    };
    globalThis.__fwSafetyTogglesHub = hub;
    return hub;
  }
  function extractToggleValues(raw) {
    const t = raw && typeof raw === "object" && "toggles" in raw ? raw.toggles : raw;
    if (!t || typeof t !== "object" || !t.safety_guardrails || typeof t.safety_guardrails !== "object") return null;
    const values = {};
    let known = 0;
    for (const d of SAFETY_TOGGLE_DEFS) {
      const val = d.group === "safety_guardrails" ? t.safety_guardrails[d.key] : t[d.key];
      if (typeof val === "boolean") { values[d.key] = val; known += 1; } else values[d.key] = null;
    }
    return known > 0 ? values : null;
  }
  function toHubPayload(values) {
    const sg = {};
    for (const d of SAFETY_TOGGLE_DEFS) if (d.group === "safety_guardrails" && typeof values[d.key] === "boolean") sg[d.key] = values[d.key];
    const out = { safety_guardrails: sg };
    if (typeof values.auto_dispatch_feature_requests === "boolean") out.auto_dispatch_feature_requests = values.auto_dispatch_feature_requests;
    if (typeof values.oss_reuse_check === "boolean") out.oss_reuse_check = values.oss_reuse_check;
    return out;
  }
  function makeEl(doc) {
    const fn = (typeof window !== "undefined" && window.fwDocElProps) || globalThis.fwDocElProps || domHelpers?.fwDocElProps;
    if (typeof fn === "function") return (tag, props, children) => fn(doc, tag, props, children);
    return function el(tag, props, children) {
      const node = doc.createElement(tag);
      for (const [k, v] of Object.entries(props || {})) {
        if (k === "dataset" && v && typeof v === "object") { for (const [dk, dv] of Object.entries(v)) node.dataset[dk] = String(dv); }
        else if (k === "attrs" && v && typeof v === "object") { for (const [ak, av] of Object.entries(v)) node.setAttribute(ak, String(av)); }
        else if (v !== undefined) node[k] = v;
      }
      for (const c of children || []) if (c !== null && c !== undefined) node.append(c);
      return node;
    };
  }
  const splitLines = text => String(text || "").split(/\r?\n/).map(s => s.trim()).filter(Boolean);
  const splitArgs = text => String(text || "").split(/\s+/).map(s => s.trim()).filter(Boolean);
  function errText(data, status) {
    if (data && typeof data === "object") {
      if (typeof data.error === "string") return data.error;
      if (data.error && typeof data.error === "object") return [data.error.code, data.error.message].filter(Boolean).join(": ") || ("HTTP " + status);
    }
    return "HTTP " + status;
  }
  async function apiJson(fetchFn, method, url, body, extraHeaders) {
    const opts = { method, credentials: "same-origin", redirect: "error", cache: "no-store" }, headers = Object.assign({}, extraHeaders || {});
    if (body !== undefined) { Object.assign(headers, { "Content-Type": "application/json" }); opts.body = JSON.stringify(body); }
    if (Object.keys(headers).length) opts.headers = headers;
    // Script and timer writes are bearer-only, so they go through the connected private bearer.
    const send = (method !== "GET" && /^\/v1\/(?:custom-scripts|hook-timers)(?:\/|$)/.test(url) && globalThis.fwPrivateFetch) || fetchFn;
    let res, data = null;
    try { res = await send(url, opts); }
    catch (err) { return { ok: false, status: 0, error: (err && err.message) || "network_error", data: null }; }
    try { data = await res.json(); } catch (_) { data = null; }
    return res.ok && data?.ok !== false
      ? { ok: true, status: res.status, error: null, data }
      : { ok: false, status: res.status, error: errText(data, res.status), data };
  }
  function mount(options) {
    const cfg = options || {}, doc = cfg.document || (typeof document !== "undefined" ? document : null);
    const fetchFn = cfg.fetch || (typeof fetch === "function" ? fetch.bind(globalThis) : null);
    if (!doc || !fetchFn) return null;
    const existing = doc.getElementById ? doc.getElementById(PANEL_ID) : null;
    if (existing && !cfg.forceRemount) return existing.__fwSafetyHooksApi || null;
    if (existing) { existing.__fwSafetyHooksCleanup?.(); existing.remove?.(); }
    const host = cfg.container || (doc.getElementById && (doc.getElementById("fleetSafetyProSection") || doc.getElementById("fleet-safety"))) || doc.body;
    if (!host) return null;
    const el = makeEl(doc), hub = ensureSafetyTogglesHub();
    const opt = (value, text, selected) => el("option", { value, textContent: text, selected: !!selected });
    const row = children => el("div", { className: "setting-row", style: "gap:6px;flex-wrap:wrap;" }, children);
    const fieldIn = (ph, label, shField, extra) => el("input", Object.assign({ placeholder: ph, ariaLabel: label, dataset: { shField } }, extra || {}));
    const actBtn = (text, onClick, accent) => {
      const b = el("button", { type: "button", className: "mini-btn" + (accent ? " is-accent" : ""), textContent: text });
      b.shAction = onClick; b.addEventListener("click", () => b.shGuard ? b.shGuard() : onClick());
      return b;
    };
    let activeTab = "hooks", editingMemory = null, draft = null, selection = 0, saving = false, toggleEpoch = 0;
    const pending = new Map(), confirmAction = cfg.confirm || (msg => globalThis.confirm(msg));
    function actions(base, buttons, key, label, effect) {
      const remove = actBtn("Delete", () => mutate(key, "DELETE", base, undefined, "Deleted " + label, "Delete failed for " + label));
      remove.className += " sh-danger"; remove.setAttribute("aria-label", "Delete " + label); buttons.push(remove);
      const group = el("div", { className: "sh-actions" }, buttons);
      const sync = () => buttons.forEach(btn => {
        btn.disabled = pending.has(base);
        if (btn === remove) btn.textContent = pending.get(base) === "Delete" ? "Deleting…" : "Delete";
      });
      sync();
      for (const button of buttons) if (button.shAction) button.shGuard = async () => {
        if (pending.has(base)) return;
        pending.set(base, button.textContent); sync();
        try {
          const ask = cfg.confirm || globalThis.ScheduleRun?.confirmRemoval || confirmAction;
          if (button !== remove || await ask("Delete " + label + "? " + effect)) await button.shAction();
        } finally {
          pending.delete(base); sync();
          if (!group.isConnected && activeTab === key) renderActive();
          if (doc.activeElement === doc.body) refreshBtn.focus?.();
        }
      };
      return group;
    }
    const state = {
      hooks: { ok: false, items: null, error: null }, scripts: { ok: false, items: null, error: null },
      memory: { ok: false, items: null, error: null }, policy: { ok: false, data: null, checkResult: null, error: null },
      requests: { ok: false, items: null, error: null }, toggles: { ok: false, data: null, error: null },
    };
    const statusEl = el("div", { className: "setting-desc mono", id: "fwShStatus", textContent: "Loading live daemon state…", attrs: { role: "status", "aria-atomic": "true" } });
    const countTag = el("span", { className: "tag mono", id: "fwShCountTag", textContent: "Status ?" });
    const refreshBtn = actBtn("Refresh", () => { refreshAll(); });
    refreshBtn.id = "fwShRefreshBtn";
    const tabBar = el("div", { className: "sub-tabs", role: "tablist", style: "display:flex;flex-wrap:wrap;gap:6px;margin:8px 0;" });
    const bodyEl = el("div", { className: "stack", id: "fwShBody" }), tabButtons = {};
    const setStatus = msg => { statusEl.textContent = String(msg || ""); };
    function updateSummaryTag() {
      const s = state[activeTab];
      if (!s || !s.ok) { countTag.textContent = "Unavailable (?)"; return; }
      if (activeTab === "policy") { countTag.textContent = s.data?.mode ? ("mode: " + s.data.mode) : "Policy ?"; return; }
      if (activeTab === "toggles") {
        const known = SAFETY_TOGGLE_DEFS.filter(d => typeof s.data?.[d.key] === "boolean");
        const on = known.filter(d => s.data[d.key] === true).length;
        countTag.textContent = known.length ? (on + "/" + known.length + " ON") : "Toggles ?";
        return;
      }
      countTag.textContent = Array.isArray(s.items) ? (s.items.length + " items") : "Count ?";
    }
    function selectTab(key) {
      activeTab = key;
      for (const sec of SECTIONS) {
        const b = tabButtons[sec.key];
        if (b) { b.className = "mini-btn" + (sec.key === activeTab ? " is-accent" : ""); b.setAttribute("aria-selected", String(sec.key === activeTab)); }
      }
      updateSummaryTag(); renderActive();
    }
    for (const sec of SECTIONS) {
      const b = actBtn(sec.label, () => selectTab(sec.key), sec.key === activeTab);
      b.dataset.shTab = sec.key; b.setAttribute("role", "tab"); b.setAttribute("aria-selected", String(sec.key === activeTab));
      tabButtons[sec.key] = b; tabBar.append(b);
    }
    async function loadList(key, url, field, fallbackErr) {
      const res = await apiJson(fetchFn, "GET", url), list = res.ok && Array.isArray(res.data?.[field]) ? res.data[field] : null;
      state[key] = list ? { ok: true, items: list, error: null } : { ok: false, items: null, error: res.error || fallbackErr };
    }
    let policyBearer = null;
    async function acquirePolicyBearer() {
      const s = await apiJson(fetchFn, "GET", "/v1/file-policy/session");
      policyBearer = s.ok && typeof s.data?.bearer === "string" && s.data.bearer ? s.data.bearer : null;
      return policyBearer ? { ok: true } : { ok: false, status: s.status || 401, error: s.error || "file_policy_session_unavailable", data: null };
    }
    async function policyApi(method, url, body) {
      if (!policyBearer) { const s = await acquirePolicyBearer(); if (!s.ok) return s; }
      let res = await apiJson(fetchFn, method, url, body, { Authorization: "Bearer " + policyBearer });
      if (res.status === 401) {
        policyBearer = null;
        const s = await acquirePolicyBearer();
        if (!s.ok) return s;
        res = await apiJson(fetchFn, method, url, body, { Authorization: "Bearer " + policyBearer });
      }
      return res;
    }
    async function loadPolicy() {
      const res = await policyApi("GET", "/v1/file-policy");
      state.policy = res.ok && typeof res.data?.mode === "string"
        ? { ok: true, data: res.data, checkResult: state.policy.checkResult, error: null }
        : { ok: false, data: null, checkResult: null, error: res.error || "invalid_file_policy_response" };
    }
    async function loadToggles() {
      const epoch = toggleEpoch, res = await apiJson(fetchFn, "GET", await togglesRoute());
      if (epoch !== toggleEpoch) return;
      const values = res.ok ? extractToggleValues(res.data) : null;
      state.toggles = values ? { ok: true, data: values, error: null } : { ok: false, data: null, error: res.error || "invalid_toggles_response" };
      if (values) hub.publish(res.data, panel);
    }
    async function toggleSetting(key, nextValue) {
      const def = SAFETY_TOGGLE_DEFS.find(d => d.key === key), pKey = "toggle:" + key;
      if (!def || !state.toggles.ok || typeof state.toggles.data?.[key] !== "boolean" || pending.has(pKey)) {
        return { ok: false, error: pending.has(pKey) ? "busy" : "unavailable" };
      }
      const prev = state.toggles.data[key], target = Boolean(nextValue);
      state.toggles.data[key] = target; pending.set(pKey, target); toggleEpoch += 1;
      if (activeTab === "toggles") { updateSummaryTag(); renderActive(); }
      const patch = def.group === "safety_guardrails" ? { safety_guardrails: { [key]: target } } : { [key]: target };
      const r = await apiJson(fetchFn, "POST", await togglesRoute(), patch);
      pending.delete(pKey); toggleEpoch += 1;
      const echoed = r.ok ? extractToggleValues(r.data) : null;
      if (!r.ok || !echoed || echoed[key] !== target) {
        if (state.toggles.data) state.toggles.data[key] = prev;
        const why = r.error || "daemon did not confirm toggle";
        setStatus("Toggle failed (" + def.label + "): " + why + " (reverted)");
        if (activeTab === "toggles") { updateSummaryTag(); renderActive(); }
        return { ok: false, error: why, reverted: true, value: prev };
      }
      state.toggles = { ok: true, data: Object.assign({}, state.toggles.data, echoed), error: null };
      hub.publish(toHubPayload(state.toggles.data), panel);
      setStatus("Saved " + def.label + " = " + (target ? "ON" : "OFF"));
      if (activeTab === "toggles") { updateSummaryTag(); renderActive(); }
      return { ok: true, value: target, data: Object.assign({}, state.toggles.data) };
    }
    const loaders = {
      hooks: () => loadList("hooks", "/v1/hook-timers", "hook_timers", "invalid_hook_timers_response"),
      scripts: () => loadList("scripts", "/v1/custom-scripts", "scripts", "invalid_custom_scripts_response"),
      memory: () => loadList("memory", "/v1/memory-files", "memory_files", "invalid_memory_files_response"),
      policy: loadPolicy,
      requests: () => loadList("requests", "/v1/feature-requests", "items", "invalid_feature_requests_response"),
      toggles: loadToggles,
    };
    async function mutate(key, method, url, body, okMsg, failPrefix, onSuccess) {
      const r = key === "policy" ? await policyApi(method, url, body) : await apiJson(fetchFn, method, url, body);
      if (!r.ok) { setStatus(failPrefix + ": " + r.error); return r; }
      if (typeof onSuccess === "function") onSuccess(r.data);
      setStatus(typeof okMsg === "function" ? okMsg(r.data) : okMsg);
      await loaders[key](); updateSummaryTag(); renderActive();
      return r;
    }
    function renderUnavailable(label, error) {
      const msg = String(error || ""), off = label === "Hook timers" && /\bhook_timers_disabled\b/i.test(msg);
      const hint = msg.replace(/^hook_timers_disabled\s*[-:—]*\s*/i, "").trim() || "Set daemon_hook_timers.enabled to true and restart the daemon.";
      return el("div", { className: off ? "setting-desc" : "setting-desc mono" }, [
        el("strong", { textContent: off ? "Hook timers disabled — " : label + " unavailable (?) — " }),
        el("span", { textContent: off ? hint : msg || "daemon endpoint unreachable" }),
      ]);
    }
    function renderHooks() {
      const s = state.hooks, nodes = [];
      if (!s.ok) nodes.push(renderUnavailable("Hook timers", s.error));
      else if (!s.items.length) nodes.push(el("div", { className: "setting-desc", textContent: "No hook timers configured (0)." }));
      else for (const t of s.items) {
        const nextStatus = t.status === "paused" ? "active" : "paused", c = t.cadence || {};
        const cadence = c.kind === "cron" ? ("cron " + c.expression) : c.kind === "once" ? ("once " + c.delay_secs + "s") : c.interval_secs != null ? ("every " + c.interval_secs + "s") : "cadence ?";
        const base = "/v1/hook-timers/" + encodeURIComponent(t.id);
        const toggleBtn = actBtn(t.status === "paused" ? "Resume" : "Pause", () => mutate("hooks", "PATCH", base, { status: nextStatus }, "Updated timer " + t.id, "Timer update failed"));
        const runBtn = actBtn("Run", async () => { const r = await apiJson(fetchFn, "POST", base + "/run"); setStatus(r.ok ? ("Queued manual run for " + t.id) : ("Run failed: " + r.error)); });
        nodes.push(row([
          el("strong", { textContent: t.name || t.id }), el("span", { className: "tag mono", textContent: t.status || "unknown" }),
          el("span", { className: "setting-desc mono", textContent: (t.command || "") + " · " + cadence }),
          actions(base, [toggleBtn, runBtn], "hooks", "timer " + (t.name || t.id), "This removes its schedule permanently."),
        ]));
      }
      const nameIn = fieldIn("Timer name", "Hook timer name", "hookName"), cmdIn = fieldIn("Command (no shell)", "Hook timer command", "hookCommand");
      const argsIn = fieldIn("Args (space-separated)", "Hook timer args", "hookArgs"), valIn = fieldIn("Seconds or cron", "Cadence value", "hookCadence", { value: "60" });
      const kindSel = el("select", { ariaLabel: "Cadence kind", dataset: { shField: "hookKind" } },
        [opt("interval", "Interval (sec)", true), opt("cron", "Cron (5-field UTC)", false), opt("once", "Once (delay sec)", false)]);
      const form = el("form", { className: "setting-row", style: "gap:6px;flex-wrap:wrap;", dataset: { shForm: "hookCreate" } },
        [nameIn, cmdIn, argsIn, kindSel, valIn, el("button", { type: "submit", className: "mini-btn is-accent", textContent: "+ Create Hook Timer" })]);
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        const k = kindSel.value, cadence = k === "cron" ? { kind: "cron", expression: valIn.value.trim() }
          : k === "once" ? { kind: "once", delay_secs: Number(valIn.value) } : { kind: "interval", interval_secs: Number(valIn.value) };
        await mutate("hooks", "POST", "/v1/hook-timers", { name: nameIn.value.trim(), command: cmdIn.value.trim(), args: splitArgs(argsIn.value), cadence },
          d => "Created hook timer " + (d?.hook_timer?.id || ""), "Create timer failed");
      });
      bodyEl.replaceChildren(...nodes, form);
    }
    function renderScripts() {
      const s = state.scripts, nodes = [];
      if (!s.ok) nodes.push(renderUnavailable("Custom scripts", s.error));
      else if (!s.items.length) nodes.push(el("div", { className: "setting-desc", textContent: "No custom scripts registered (0)." }));
      else for (const sc of s.items) {
        const enabled = !!(sc.permissions && sc.permissions.enabled);
        const base = "/v1/custom-scripts/" + encodeURIComponent(sc.id);
        const permPatch = { permissions: Object.assign({}, sc.permissions || {}, { enabled: !enabled }) };
        const toggleBtn = actBtn(enabled ? "Disable" : "Enable", () => mutate("scripts", "PATCH", base, permPatch, "Updated script " + sc.id, "Script update failed"));
        const runBtn = actBtn("Run", async () => {
          const body = {};
          if (sc.permissions?.policy === "confirm") {
            if (!(await confirmAction("Run " + (sc.name || sc.id) + " at revision " + sc.updated_at_ms + "?"))) return;
            body.confirmed_revision = sc.updated_at_ms;
          }
          const r = await apiJson(fetchFn, "POST", base + "/run", body);
          const result = r.data?.result, left = result?.survivors, cnt = Number.isInteger(left?.count) && left.count > 0 ? left.count : null;
          const cleanup = !result || left?.status === "none" ? "" : left?.status === "some" && cnt !== null ? "; processes still running after kill: " + cnt : "; process exit could not be verified";
          setStatus(sc.id + (r.ok && result?.success ? " ran successfully" : " failed: " + (r.error || (result?.timed_out ? "timed out" : "exit " + (result?.exit_code ?? "unknown")))) + cleanup);
        });
        nodes.push(row([
          el("strong", { textContent: sc.name || sc.id }), el("span", { className: "tag mono", textContent: (sc.invocation || "direct") + " · " + (enabled ? "enabled" : "disabled") }),
          el("span", { className: "setting-desc mono", textContent: sc.path || "" }),
          actions(base, [toggleBtn, runBtn], "scripts", "registration " + (sc.name || sc.id), "The script file will remain on disk."),
        ]));
      }
      const nameIn = fieldIn("Script name", "Script name", "scriptName"), pathIn = fieldIn("Absolute script path", "Script path", "scriptPath");
      const invSel = el("select", { ariaLabel: "Invocation", dataset: { shField: "scriptInvocation" } }, ["direct", "python", "node", "deno", "ruby"].map((m, i) => opt(m, m, i === 0)));
      const form = el("form", { className: "setting-row", style: "gap:6px;flex-wrap:wrap;", dataset: { shForm: "scriptCreate" } },
        [nameIn, pathIn, invSel, el("button", { type: "submit", className: "mini-btn is-accent", textContent: "+ Register Script" })]);
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        await mutate("scripts", "POST", "/v1/custom-scripts", { name: nameIn.value.trim(), path: pathIn.value.trim(), invocation: invSel.value },
          d => "Registered script " + (d?.script?.id || ""), "Register script failed");
      });
      bodyEl.replaceChildren(...nodes, form);
    }
    function renderMemory() {
      const s = state.memory, nodes = [];
      if (!s.ok) nodes.push(renderUnavailable("Memory files", s.error));
      else if (!s.items.length) nodes.push(el("div", { className: "setting-desc", textContent: "No memory files saved yet (0)." }));
      else for (const f of s.items) {
        nodes.push(row([
          el("strong", { className: "mono", textContent: f.slot_key }), el("span", { className: "setting-desc mono", textContent: f.bytes != null ? (f.bytes + " B") : "? B" }),
          actBtn("Edit", async () => {
            if (saving) return;
            const token = ++selection;
            if (draft && !(await confirmAction("Discard unsaved memory edits and open " + f.slot_key + "?"))) return;
            if (token !== selection || saving) return;
            const r = await apiJson(fetchFn, "GET", "/v1/memory-files/" + encodeURIComponent(f.slot_key));
            if (token !== selection) return;
            if (r.ok && r.data?.memory_file?.slot_key === f.slot_key) { draft = null; editingMemory = r.data.memory_file; setStatus("Loaded memory slot " + f.slot_key); renderActive(); }
            else setStatus("Load memory slot failed: " + r.error);
          }),
        ]));
      }
      const slotIn = fieldIn("Slot key (e.g. global__shared)", "Memory slot key", "memorySlot", { value: draft?.slot ?? editingMemory?.slot_key ?? "global__shared" });
      const contentIn = el("textarea", { rows: 4, value: draft?.content ?? editingMemory?.content ?? "",
        placeholder: "Markdown memory content", ariaLabel: "Memory file content", style: "width:100%;", dataset: { shField: "memoryContent" } });
      const capture = () => { ++selection; draft = { slot: slotIn.value, content: contentIn.value }; };
      slotIn.addEventListener("input", capture); contentIn.addEventListener("input", capture);
      const form = el("form", { className: "stack", style: "gap:6px;", dataset: { shForm: "memorySave" } },
        [row([slotIn, el("button", { type: "submit", className: "mini-btn is-accent", textContent: "Save Memory Slot" })]), contentIn]);
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        if (saving) return;
        capture();
        const submitted = draft, key = submitted.slot.trim(), payload = { content: submitted.content };
        if (editingMemory?.slot_key === key && editingMemory.sha256) payload.expected_sha256 = editingMemory.sha256; else payload.create_only = true;
        saving = true;
        try {
          await mutate("memory", "PUT", "/v1/memory-files/" + encodeURIComponent(key), payload, "Saved memory slot " + key, "Save memory failed", data => {
            if (data?.memory_file?.slot_key === key) { editingMemory = data.memory_file; if (draft === submitted) draft = null; }
          });
        } finally { saving = false; }
      });
      bodyEl.replaceChildren(...nodes, form);
    }
    function renderPolicy() {
      const s = state.policy, nodes = [];
      if (!s.ok) nodes.push(renderUnavailable("File policy", s.error));
      else {
        const p = s.data, area = (val, ph, label, field) => el("textarea", { rows: 2, value: (val || []).join("\n"), placeholder: ph, ariaLabel: label, dataset: { shField: field } });
        const modeSel = el("select", { ariaLabel: "File policy mode", dataset: { shField: "policyMode" } },
          [opt("specific", "specific (allowlist)", p.mode === "specific"), opt("exclusions", "exclusions", p.mode === "exclusions"), opt("full_access", "full_access", p.mode === "full_access")]);
        const rootsIn = area(p.allowed_roots, "Allowed roots (one per line)", "Allowed roots", "policyRoots");
        const pathsIn = area(p.blocked_paths, "Blocked paths (one per line)", "Blocked paths", "policyBlockedPaths");
        const globsIn = area(p.blocked_globs, "Blocked globs (one per line)", "Blocked globs", "policyBlockedGlobs");
        const form = el("form", { className: "stack", style: "gap:6px;", dataset: { shForm: "policySave" } },
          [row([el("span", { textContent: "Mode" }), modeSel, el("button", { type: "submit", className: "mini-btn is-accent", textContent: "Save File Policy" })]), rootsIn, pathsIn, globsIn]);
        form.addEventListener("submit", async (e) => {
          e.preventDefault();
          await mutate("policy", "POST", "/v1/file-policy", {
            mode: modeSel.value, allowed_roots: splitLines(rootsIn.value), blocked_paths: splitLines(pathsIn.value),
            blocked_globs: splitLines(globsIn.value), project_exclusions: Array.isArray(p.project_exclusions) ? p.project_exclusions : [],
          }, "Saved file policy (" + modeSel.value + ")", "Save file policy failed");
        });
        const checkIn = fieldIn("Test path against policy", "Test path", "policyCheckPath");
        const checkForm = el("form", { className: "setting-row", style: "gap:6px;", dataset: { shForm: "policyCheck" } },
          [checkIn, el("button", { type: "submit", className: "mini-btn", textContent: "Check Path" })]);
        checkForm.addEventListener("submit", async (e) => {
          e.preventDefault();
          const r = await policyApi("POST", "/v1/file-policy/check", { path: checkIn.value.trim() });
          state.policy.checkResult = r.ok ? r.data : { error: r.error }; renderActive();
        });
        nodes.push(form, checkForm);
        if (s.checkResult) {
          const msg = s.checkResult.error ? ("Check failed: " + s.checkResult.error) : ((s.checkResult.allowed ? "ALLOWED" : "DENIED") + " (" + (s.checkResult.reason || "unknown") + ")");
          nodes.push(el("div", { className: "setting-desc mono", textContent: msg }));
        }
      }
      bodyEl.replaceChildren(...nodes);
    }
    function renderRequests() {
      const s = state.requests, nodes = [];
      if (!s.ok) nodes.push(renderUnavailable("Feature requests", s.error));
      else if (!s.items.length) nodes.push(el("div", { className: "setting-desc", textContent: "No feature requests queued (0)." }));
      else for (const item of s.items) {
        const base = "/v1/feature-requests/" + encodeURIComponent(item.id);
        const statusSel = el("select", { ariaLabel: "Status for " + item.id }, ["queued", "triaged", "dispatched", "done"].map(st => opt(st, st, item.status === st)));
        statusSel.addEventListener("change", () => mutate("requests", "PATCH", base, { status: statusSel.value }, "Updated request " + item.id, "Update request failed"));
        nodes.push(row([
          el("strong", { className: "mono", textContent: item.project_id || "project ?" }), el("span", { className: "tag mono", textContent: item.priority || "normal" }),
          el("span", { className: "setting-desc", textContent: item.prompt || "" }), actions(base, [statusSel], "requests", "request " + item.id, "This cannot be undone."),
        ]));
      }
      const projIn = fieldIn("Project ID", "Feature request project ID", "frProject"), promptIn = fieldIn("Feature request prompt", "Feature request prompt", "frPrompt");
      const prioSel = el("select", { ariaLabel: "Priority", dataset: { shField: "frPriority" } }, ["low", "normal", "high"].map(p => opt(p, p, p === "normal")));
      const form = el("form", { className: "setting-row", style: "gap:6px;flex-wrap:wrap;", dataset: { shForm: "frCreate" } },
        [projIn, promptIn, prioSel, el("button", { type: "submit", className: "mini-btn is-accent", textContent: "+ Add Request" })]);
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        await mutate("requests", "POST", "/v1/feature-requests", { project_id: projIn.value.trim(), prompt: promptIn.value.trim(), priority: prioSel.value },
          d => "Added feature request " + (d?.item?.id || ""), "Add request failed");
      });
      bodyEl.replaceChildren(...nodes, form);
    }
    function renderToggles() {
      const s = state.toggles, nodes = [];
      if (!s.ok) nodes.push(renderUnavailable("Safety toggles", s.error));
      else for (const def of SAFETY_TOGGLE_DEFS) {
        const val = s.data?.[def.key], known = typeof val === "boolean", on = known && val === true, busy = pending.has("toggle:" + def.key);
        const btn = el("button", { type: "button", className: "hw-toggle" + (busy ? " is-busy" : ""), disabled: !known || busy,
          dataset: { shToggle: def.key }, attrs: { role: "switch", "aria-checked": String(on), "aria-label": def.label } });
        btn.addEventListener("click", () => { if (known && !busy) toggleSetting(def.key, !on); });
        nodes.push(row([el("strong", { textContent: def.label }), el("span", { className: "tag mono" + (on ? " ok" : ""), textContent: known ? (on ? "ON" : "OFF") : "Unknown" }), btn]));
      }
      bodyEl.replaceChildren(...nodes);
    }
    const renderers = { hooks: renderHooks, scripts: renderScripts, memory: renderMemory, policy: renderPolicy, requests: renderRequests, toggles: renderToggles };
    const renderActive = () => renderers[activeTab]();
    const unsubHub = hub.subscribe((snap, source) => {
      if (source === panel || !snap) return;
      const next = extractToggleValues(snap);
      if (!next) return;
      state.toggles = { ok: true, data: Object.assign({}, state.toggles.data || {}, next), error: null };
      if (activeTab === "toggles") { updateSummaryTag(); renderActive(); }
    });
    async function refreshAll() {
      setStatus("Refreshing live safety & hooks endpoints…");
      await Promise.all(Object.values(loaders).map(fn => fn()));
      updateSummaryTag(); renderActive();
      const failed = SECTIONS.filter(sec => !state[sec.key].ok).map(sec => sec.label);
      setStatus(failed.length ? ("Unavailable: " + failed.join(", ")) : "All live safety & hooks endpoints synced.");
      return state;
    }
    const title = el("div", { className: "panel-title" }, [el("span", { className: "led accent" }), el("span", { textContent: "Safety, Hooks, Scripts, Policy & Memory" })]);
    const panel = el("div", { className: "panel", id: PANEL_ID, dataset: { minId: "safety-hooks-live" } },
      [el("div", { className: "panel-head" }, [title, el("div", { className: "fw-head-right" }, [countTag, refreshBtn])]), tabBar, statusEl, bodyEl]);
    const api = { panel, refreshAll, selectTab, toggleSetting, getState: () => state };
    panel.__fwSafetyHooksApi = api; panel.__fwSafetyHooksCleanup = unsubHub;
    host.append(panel);
    if (cfg.autoLoad !== false) (globalThis.fwWhenShown || ((_, run) => run()))(panel, refreshAll);
    return api;
  }
  const exported = { mount, apiJson, SECTIONS, SAFETY_TOGGLE_DEFS, ensureSafetyTogglesHub, PANEL_ID };
  if (typeof window !== "undefined") {
    window.__fwSafetyHooksPanel = exported;
    if (typeof document !== "undefined") {
      if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", () => mount()); else mount();
    }
  }
  if (typeof module !== "undefined" && module.exports) module.exports = exported;
})();
