/* Safety and hooks use the live daemon. Render untrusted values via DOM text only. */
(function () {
  "use strict";
  const domHelpers = typeof require === "function" ? require("./dom_helpers.js") : null;
  const PANEL_ID = "fwSafetyHooksLivePanel";
  const SECTIONS = [
    { key: "hooks", label: "Hook Timers" },
    { key: "scripts", label: "Custom Scripts" },
    { key: "memory", label: "Memory Files" },
    { key: "policy", label: "File Policy" },
    { key: "requests", label: "Feature Requests" },
  ];
  function makeEl(doc) {
    const fn = (typeof window !== "undefined" && window.fwDocElProps) || globalThis.fwDocElProps || domHelpers?.fwDocElProps;
    if (typeof fn === "function") return (tag, props, children) => fn(doc, tag, props, children);
    return function el(tag, props, children) {
      const node = doc.createElement(tag);
      for (const [k, v] of Object.entries(props || {})) {
        if (k === "dataset" && v && typeof v === "object") { for (const [dk, dv] of Object.entries(v)) node.dataset[dk] = String(dv); }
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
      if (data.error && typeof data.error === "object") {
        return [data.error.code, data.error.message].filter(Boolean).join(": ") || ("HTTP " + status);
      }
    }
    return "HTTP " + status;
  }
  async function apiJson(fetchFn, method, url, body, extraHeaders) {
    const opts = { method, credentials: "same-origin", redirect: "error", cache: "no-store" };
    const headers = Object.assign({}, extraHeaders || {});
    if (body !== undefined) Object.assign(headers, { "Content-Type": "application/json" }), opts.body = JSON.stringify(body);
    if (Object.keys(headers).length) opts.headers = headers;
    // Script and timer writes are bearer-only, so they go through the connected private bearer.
    const send = (method !== "GET" && /^\/v1\/(?:custom-scripts|hook-timers)(?:\/|$)/.test(url) && globalThis.fwPrivateFetch) || fetchFn;
    let res;
    try { res = await send(url, opts); }
    catch (err) { return { ok: false, status: 0, error: (err && err.message) || "network_error", data: null }; }
    let data = null;
    try { data = await res.json(); } catch (_) { data = null; }
    return res.ok && data?.ok !== false
      ? { ok: true, status: res.status, error: null, data }
      : { ok: false, status: res.status, error: errText(data, res.status), data };
  }
  function mount(options) {
    const cfg = options || {};
    const doc = cfg.document || (typeof document !== "undefined" ? document : null);
    const fetchFn = cfg.fetch || (typeof fetch === "function" ? fetch.bind(globalThis) : null);
    if (!doc || !fetchFn) return null;
    const existing = doc.getElementById ? doc.getElementById(PANEL_ID) : null;
    if (existing && !cfg.forceRemount) return existing.__fwSafetyHooksApi || null;
    if (existing && existing.remove) existing.remove();
    const host = cfg.container
      || (doc.getElementById && (doc.getElementById("fleetSafetyProSection") || doc.getElementById("fleet-safety")))
      || doc.body;
    if (!host) return null;
    const el = makeEl(doc);
    const opt = (value, text, selected) => el("option", { value, textContent: text, selected: !!selected });
    const row = children => el("div", { className: "setting-row", style: "gap:6px;flex-wrap:wrap;" }, children);
    const actBtn = (text, onClick, accent) => {
      const b = el("button", { type: "button", className: "mini-btn" + (accent ? " is-accent" : ""), textContent: text });
      b.shAction = onClick;
      b.addEventListener("click", () => b.shGuard ? b.shGuard() : onClick());
      return b;
    };
    let activeTab = "hooks";
    let editingMemory = null, draft = null, selection = 0, saving = false;
    const pending = new Map();
    const confirmAction = cfg.confirm || (msg => globalThis.confirm(msg));
    function actions(base, buttons, key, label, effect) {
      const remove = actBtn("Delete", () => mutate(key, "DELETE", base, undefined, "Deleted " + label, "Delete failed for " + label));
      remove.className += " sh-danger";
      remove.setAttribute("aria-label", "Delete " + label);
      buttons.push(remove);
      const group = el("div", { className: "sh-actions" }, buttons);
      const sync = () => buttons.forEach(btn => {
        btn.disabled = pending.has(base);
        if (btn === remove) btn.textContent = pending.get(base) === "Delete" ? "Deleting…" : "Delete";
      });
      sync();
      for (const button of buttons) if (button.shAction) button.shGuard = async () => {
        if (pending.has(base)) return;
        pending.set(base, button.textContent);
        sync();
        try {
          const ask = cfg.confirm || globalThis.ScheduleRun?.confirmRemoval || confirmAction;
          if (button !== remove || await ask("Delete " + label + "? " + effect)) await button.shAction();
        }
        finally {
          pending.delete(base);
          sync();
          if (!group.isConnected && activeTab === key) renderActive();
          if (doc.activeElement === doc.body) refreshBtn.focus?.();
        }
      };
      return group;
    }
    const state = {
      hooks: { ok: false, items: null, error: null },
      scripts: { ok: false, items: null, error: null },
      memory: { ok: false, items: null, error: null },
      policy: { ok: false, data: null, checkResult: null, error: null },
      requests: { ok: false, items: null, error: null },
    };
    const statusEl = el("div", { className: "setting-desc mono", id: "fwShStatus", textContent: "Loading live daemon state…" });
    statusEl.setAttribute("role", "status");
    statusEl.setAttribute("aria-atomic", "true");
    const countTag = el("span", { className: "tag mono", id: "fwShCountTag", textContent: "Status ?" });
    const refreshBtn = actBtn("Refresh", () => { refreshAll(); });
    refreshBtn.id = "fwShRefreshBtn";
    const tabBar = el("div", { className: "sub-tabs", role: "tablist", style: "display:flex;flex-wrap:wrap;gap:6px;margin:8px 0;" });
    const bodyEl = el("div", { className: "stack", id: "fwShBody" });
    const tabButtons = {};
    const setStatus = msg => { statusEl.textContent = String(msg || ""); };
    function updateSummaryTag() {
      const s = state[activeTab];
      if (!s || !s.ok) { countTag.textContent = "Unavailable (?)"; return; }
      if (activeTab === "policy") {
        countTag.textContent = s.data && s.data.mode ? ("mode: " + s.data.mode) : "Policy ?";
        return;
      }
      countTag.textContent = Array.isArray(s.items) ? (s.items.length + " items") : "Count ?";
    }
    function selectTab(key) {
      activeTab = key;
      for (const sec of SECTIONS) {
        const b = tabButtons[sec.key];
        if (!b) continue;
        b.className = "mini-btn" + (sec.key === activeTab ? " is-accent" : "");
        b.setAttribute("aria-selected", String(sec.key === activeTab));
      }
      updateSummaryTag();
      renderActive();
    }
    for (const sec of SECTIONS) {
      const b = actBtn(sec.label, () => selectTab(sec.key), sec.key === activeTab);
      b.dataset.shTab = sec.key;
      b.setAttribute("role", "tab");
      b.setAttribute("aria-selected", String(sec.key === activeTab));
      tabButtons[sec.key] = b;
      tabBar.append(b);
    }
    async function loadList(key, url, field, fallbackErr) {
      const res = await apiJson(fetchFn, "GET", url);
      const list = res.ok && res.data && Array.isArray(res.data[field]) ? res.data[field] : null;
      state[key] = list
        ? { ok: true, items: list, error: null }
        : { ok: false, items: null, error: res.error || fallbackErr };
    }
    let policyBearer = null;
    async function acquirePolicyBearer() {
      const s = await apiJson(fetchFn, "GET", "/v1/file-policy/session");
      policyBearer = s.ok && s.data && typeof s.data.bearer === "string" && s.data.bearer ? s.data.bearer : null;
      return policyBearer
        ? { ok: true }
        : { ok: false, status: s.status || 401, error: s.error || "file_policy_session_unavailable", data: null };
    }
    async function policyApi(method, url, body) {
      if (!policyBearer) {
        const s = await acquirePolicyBearer();
        if (!s.ok) return s;
      }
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
      const valid = res.ok && res.data && typeof res.data.mode === "string";
      state.policy = valid
        ? { ok: true, data: res.data, checkResult: state.policy.checkResult, error: null }
        : { ok: false, data: null, checkResult: null, error: res.error || "invalid_file_policy_response" };
    }
    const loaders = {
      hooks: () => loadList("hooks", "/v1/hook-timers", "hook_timers", "invalid_hook_timers_response"),
      scripts: () => loadList("scripts", "/v1/custom-scripts", "scripts", "invalid_custom_scripts_response"),
      memory: () => loadList("memory", "/v1/memory-files", "memory_files", "invalid_memory_files_response"),
      policy: loadPolicy,
      requests: () => loadList("requests", "/v1/feature-requests", "items", "invalid_feature_requests_response"),
    };
    async function mutate(key, method, url, body, okMsg, failPrefix, onSuccess) {
      const r = key === "policy"
        ? await policyApi(method, url, body)
        : await apiJson(fetchFn, method, url, body);
      if (!r.ok) {
        setStatus(failPrefix + ": " + r.error);
        return r;
      }
      if (typeof onSuccess === "function") onSuccess(r.data);
      setStatus(typeof okMsg === "function" ? okMsg(r.data) : okMsg);
      await loaders[key]();
      updateSummaryTag();
      renderActive();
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
        const nextStatus = t.status === "paused" ? "active" : "paused";
        const c = t.cadence || {};
        const cadence = c.kind === "cron" ? ("cron " + c.expression)
          : c.kind === "once" ? ("once " + c.delay_secs + "s")
          : c.interval_secs != null ? ("every " + c.interval_secs + "s") : "cadence ?";
        const base = "/v1/hook-timers/" + encodeURIComponent(t.id);
        nodes.push(row([
          el("strong", { textContent: t.name || t.id }),
          el("span", { className: "tag mono", textContent: t.status || "unknown" }),
          el("span", { className: "setting-desc mono", textContent: (t.command || "") + " · " + cadence }),
          actions(base, [actBtn(t.status === "paused" ? "Resume" : "Pause", () => mutate("hooks", "PATCH", base, { status: nextStatus }, "Updated timer " + t.id, "Timer update failed")),
          actBtn("Run", async () => {
            const r = await apiJson(fetchFn, "POST", base + "/run");
            setStatus(r.ok ? ("Queued manual run for " + t.id) : ("Run failed: " + r.error));
          }),
          ], "hooks", "timer " + (t.name || t.id), "This removes its schedule permanently."),
        ]));
      }
      const nameIn = el("input", { placeholder: "Timer name", ariaLabel: "Hook timer name", dataset: { shField: "hookName" } });
      const cmdIn = el("input", { placeholder: "Command (no shell)", ariaLabel: "Hook timer command", dataset: { shField: "hookCommand" } });
      const argsIn = el("input", { placeholder: "Args (space-separated)", ariaLabel: "Hook timer args", dataset: { shField: "hookArgs" } });
      const kindSel = el("select", { ariaLabel: "Cadence kind", dataset: { shField: "hookKind" } }, [
        opt("interval", "Interval (sec)", true), opt("cron", "Cron (5-field UTC)", false), opt("once", "Once (delay sec)", false),
      ]);
      const valIn = el("input", { value: "60", placeholder: "Seconds or cron", ariaLabel: "Cadence value", dataset: { shField: "hookCadence" } });
      const form = el("form", { className: "setting-row", style: "gap:6px;flex-wrap:wrap;", dataset: { shForm: "hookCreate" } }, [
        nameIn, cmdIn, argsIn, kindSel, valIn,
        el("button", { type: "submit", className: "mini-btn is-accent", textContent: "+ Create Hook Timer" }),
      ]);
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        const k = kindSel.value;
        const cadence = k === "cron" ? { kind: "cron", expression: valIn.value.trim() }
          : k === "once" ? { kind: "once", delay_secs: Number(valIn.value) }
          : { kind: "interval", interval_secs: Number(valIn.value) };
        await mutate("hooks", "POST", "/v1/hook-timers", {
          name: nameIn.value.trim(), command: cmdIn.value.trim(), args: splitArgs(argsIn.value), cadence,
        }, d => "Created hook timer " + (d && d.hook_timer ? d.hook_timer.id : ""), "Create timer failed");
      });
      nodes.push(form);
      bodyEl.replaceChildren(...nodes);
    }
    function renderScripts() {
      const s = state.scripts, nodes = [];
      if (!s.ok) nodes.push(renderUnavailable("Custom scripts", s.error));
      else if (!s.items.length) nodes.push(el("div", { className: "setting-desc", textContent: "No custom scripts registered (0)." }));
      else for (const sc of s.items) {
        const enabled = !!(sc.permissions && sc.permissions.enabled);
        const base = "/v1/custom-scripts/" + encodeURIComponent(sc.id);
        nodes.push(row([
          el("strong", { textContent: sc.name || sc.id }),
          el("span", { className: "tag mono", textContent: (sc.invocation || "direct") + " · " + (enabled ? "enabled" : "disabled") }),
          el("span", { className: "setting-desc mono", textContent: sc.path || "" }),
          actions(base, [actBtn(enabled ? "Disable" : "Enable", () => mutate("scripts", "PATCH", base, {
            permissions: Object.assign({}, sc.permissions || {}, { enabled: !enabled }),
          }, "Updated script " + sc.id, "Script update failed")),
          actBtn("Run", async () => {
            const body = {};
            if (sc.permissions?.policy === "confirm") {
              if (!(await confirmAction("Run " + (sc.name || sc.id) + " at revision " + sc.updated_at_ms + "?"))) return;
              body.confirmed_revision = sc.updated_at_ms;
            }
            const r = await apiJson(fetchFn, "POST", base + "/run", body);
            const result = r.data?.result, left = result?.survivors, cnt = Number.isInteger(left?.count) && left.count > 0 ? left.count : null;
            const cleanup = !result || left?.status === "none" ? "" : left?.status === "some" && cnt !== null ? "; processes still running after kill: " + cnt : "; process exit could not be verified";
            setStatus(sc.id + (r.ok && result?.success ? " ran successfully" : " failed: " +
              (r.error || (result?.timed_out ? "timed out" : "exit " + (result?.exit_code ?? "unknown")))) + cleanup);
          }),
          ], "scripts", "registration " + (sc.name || sc.id), "The script file will remain on disk."),
        ]));
      }
      const nameIn = el("input", { placeholder: "Script name", ariaLabel: "Script name", dataset: { shField: "scriptName" } });
      const pathIn = el("input", { placeholder: "Absolute script path", ariaLabel: "Script path", dataset: { shField: "scriptPath" } });
      const invSel = el("select", { ariaLabel: "Invocation", dataset: { shField: "scriptInvocation" } },
        ["direct", "python", "node", "deno", "ruby"].map((m, i) => opt(m, m, i === 0)));
      const form = el("form", { className: "setting-row", style: "gap:6px;flex-wrap:wrap;", dataset: { shForm: "scriptCreate" } }, [
        nameIn, pathIn, invSel, el("button", { type: "submit", className: "mini-btn is-accent", textContent: "+ Register Script" }),
      ]);
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        await mutate("scripts", "POST", "/v1/custom-scripts", {
          name: nameIn.value.trim(), path: pathIn.value.trim(), invocation: invSel.value,
        }, d => "Registered script " + (d && d.script ? d.script.id : ""), "Register script failed");
      });
      nodes.push(form);
      bodyEl.replaceChildren(...nodes);
    }
    function renderMemory() {
      const s = state.memory, nodes = [];
      if (!s.ok) nodes.push(renderUnavailable("Memory files", s.error));
      else if (!s.items.length) nodes.push(el("div", { className: "setting-desc", textContent: "No memory files saved yet (0)." }));
      else for (const f of s.items) {
        nodes.push(row([
          el("strong", { className: "mono", textContent: f.slot_key }),
          el("span", { className: "setting-desc mono", textContent: f.bytes != null ? (f.bytes + " B") : "? B" }),
          actBtn("Edit", async () => {
            if (saving) return;
            const token = ++selection;
            if (draft && !(await confirmAction("Discard unsaved memory edits and open " + f.slot_key + "?"))) return;
            if (token !== selection || saving) return;
            const r = await apiJson(fetchFn, "GET", "/v1/memory-files/" + encodeURIComponent(f.slot_key));
            if (token !== selection) return;
            if (r.ok && r.data?.memory_file?.slot_key === f.slot_key) {
              draft = null;
              editingMemory = r.data.memory_file;
              setStatus("Loaded memory slot " + f.slot_key);
              renderActive();
            } else setStatus("Load memory slot failed: " + r.error);
          }),
        ]));
      }
      const slotIn = el("input", {
        value: draft?.slot ?? editingMemory?.slot_key ?? "global__shared",
        placeholder: "Slot key (e.g. global__shared)", ariaLabel: "Memory slot key", dataset: { shField: "memorySlot" },
      });
      const contentIn = el("textarea", {
        rows: 4, value: draft?.content ?? editingMemory?.content ?? "",
        placeholder: "Markdown memory content", ariaLabel: "Memory file content", style: "width:100%;", dataset: { shField: "memoryContent" },
      });
      const capture = () => { ++selection; draft = { slot: slotIn.value, content: contentIn.value }; };
      slotIn.addEventListener("input", capture);
      contentIn.addEventListener("input", capture);
      const form = el("form", { className: "stack", style: "gap:6px;", dataset: { shForm: "memorySave" } }, [
        row([slotIn, el("button", { type: "submit", className: "mini-btn is-accent", textContent: "Save Memory Slot" })]),
        contentIn,
      ]);
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        if (saving) return;
        capture();
        const submitted = draft, key = submitted.slot.trim();
        const payload = { content: submitted.content };
        if (editingMemory?.slot_key === key && editingMemory.sha256) payload.expected_sha256 = editingMemory.sha256;
        else payload.create_only = true;
        saving = true;
        try {
          await mutate("memory", "PUT", "/v1/memory-files/" + encodeURIComponent(key), payload,
            "Saved memory slot " + key, "Save memory failed", data => {
              if (data?.memory_file?.slot_key !== key) return;
              editingMemory = data.memory_file;
              if (draft === submitted) draft = null;
            });
        } finally { saving = false; }
      });
      nodes.push(form);
      bodyEl.replaceChildren(...nodes);
    }
    function renderPolicy() {
      const s = state.policy;
      const nodes = [];
      if (!s.ok) {
        nodes.push(renderUnavailable("File policy", s.error));
      } else {
        const p = s.data;
        const modeSel = el("select", { ariaLabel: "File policy mode", dataset: { shField: "policyMode" } }, [
          opt("specific", "specific (allowlist)", p.mode === "specific"),
          opt("exclusions", "exclusions", p.mode === "exclusions"),
          opt("full_access", "full_access", p.mode === "full_access"),
        ]);
        const rootsIn = el("textarea", {
          rows: 2, value: (p.allowed_roots || []).join("\n"),
          placeholder: "Allowed roots (one per line)", ariaLabel: "Allowed roots",
          dataset: { shField: "policyRoots" },
        });
        const pathsIn = el("textarea", {
          rows: 2, value: (p.blocked_paths || []).join("\n"),
          placeholder: "Blocked paths (one per line)", ariaLabel: "Blocked paths",
          dataset: { shField: "policyBlockedPaths" },
        });
        const globsIn = el("textarea", {
          rows: 2, value: (p.blocked_globs || []).join("\n"),
          placeholder: "Blocked globs (one per line)", ariaLabel: "Blocked globs",
          dataset: { shField: "policyBlockedGlobs" },
        });
        const form = el("form", { className: "stack", style: "gap:6px;", dataset: { shForm: "policySave" } }, [
          row([el("span", { textContent: "Mode" }), modeSel, el("button", { type: "submit", className: "mini-btn is-accent", textContent: "Save File Policy" })]),
          rootsIn, pathsIn, globsIn,
        ]);
        form.addEventListener("submit", async (e) => {
          e.preventDefault();
          await mutate("policy", "POST", "/v1/file-policy", {
            mode: modeSel.value, allowed_roots: splitLines(rootsIn.value),
            blocked_paths: splitLines(pathsIn.value), blocked_globs: splitLines(globsIn.value),
            project_exclusions: Array.isArray(p.project_exclusions) ? p.project_exclusions : [],
          }, "Saved file policy (" + modeSel.value + ")", "Save file policy failed");
        });
        const checkIn = el("input", { placeholder: "Test path against policy", ariaLabel: "Test path", dataset: { shField: "policyCheckPath" } });
        const checkForm = el("form", { className: "setting-row", style: "gap:6px;", dataset: { shForm: "policyCheck" } }, [
          checkIn, el("button", { type: "submit", className: "mini-btn", textContent: "Check Path" }),
        ]);
        checkForm.addEventListener("submit", async (e) => {
          e.preventDefault();
          const r = await policyApi("POST", "/v1/file-policy/check", { path: checkIn.value.trim() });
          state.policy.checkResult = r.ok ? r.data : { error: r.error };
          renderActive();
        });
        nodes.push(form, checkForm);
        if (s.checkResult) {
          const msg = s.checkResult.error
            ? ("Check failed: " + s.checkResult.error)
            : ((s.checkResult.allowed ? "ALLOWED" : "DENIED") + " (" + (s.checkResult.reason || "unknown") + ")");
          nodes.push(el("div", { className: "setting-desc mono", textContent: msg }));
        }
      }
      bodyEl.replaceChildren(...nodes);
    }
    function renderRequests() {
      const s = state.requests;
      const nodes = [];
      if (!s.ok) nodes.push(renderUnavailable("Feature requests", s.error));
      else if (!s.items.length) nodes.push(el("div", { className: "setting-desc", textContent: "No feature requests queued (0)." }));
      else for (const item of s.items) {
        const base = "/v1/feature-requests/" + encodeURIComponent(item.id);
        const statusSel = el("select", { ariaLabel: "Status for " + item.id },
          ["queued", "triaged", "dispatched", "done"].map(st => opt(st, st, item.status === st)));
        statusSel.addEventListener("change", () =>
          mutate("requests", "PATCH", base, { status: statusSel.value }, "Updated request " + item.id, "Update request failed"));
        nodes.push(row([
          el("strong", { className: "mono", textContent: item.project_id || "project ?" }),
          el("span", { className: "tag mono", textContent: item.priority || "normal" }),
          el("span", { className: "setting-desc", textContent: item.prompt || "" }),
          actions(base, [statusSel], "requests", "request " + item.id, "This cannot be undone."),
        ]));
      }
      const projIn = el("input", { placeholder: "Project ID", ariaLabel: "Feature request project ID", dataset: { shField: "frProject" } });
      const promptIn = el("input", { placeholder: "Feature request prompt", ariaLabel: "Feature request prompt", dataset: { shField: "frPrompt" } });
      const prioSel = el("select", { ariaLabel: "Priority", dataset: { shField: "frPriority" } },
        ["low", "normal", "high"].map(p => opt(p, p, p === "normal")));
      const form = el("form", { className: "setting-row", style: "gap:6px;flex-wrap:wrap;", dataset: { shForm: "frCreate" } }, [
        projIn, promptIn, prioSel, el("button", { type: "submit", className: "mini-btn is-accent", textContent: "+ Add Request" }),
      ]);
      form.addEventListener("submit", async (e) => {
        e.preventDefault();
        await mutate("requests", "POST", "/v1/feature-requests", {
          project_id: projIn.value.trim(), prompt: promptIn.value.trim(), priority: prioSel.value,
        }, d => "Added feature request " + (d && d.item ? d.item.id : ""), "Add request failed");
      });
      nodes.push(form);
      bodyEl.replaceChildren(...nodes);
    }
    const renderers = { hooks: renderHooks, scripts: renderScripts, memory: renderMemory, policy: renderPolicy, requests: renderRequests };
    const renderActive = () => renderers[activeTab]();
    async function refreshAll() {
      setStatus("Refreshing live safety & hooks endpoints…");
      await Promise.all(Object.values(loaders).map(fn => fn()));
      updateSummaryTag();
      renderActive();
      const failed = SECTIONS.filter(sec => !state[sec.key].ok).map(sec => sec.label);
      setStatus(failed.length ? ("Unavailable: " + failed.join(", ")) : "All live safety & hooks endpoints synced.");
      return state;
    }
    const panel = el("div", { className: "panel", id: PANEL_ID, dataset: { minId: "safety-hooks-live" } }, [
      el("div", { className: "panel-head" }, [
        el("div", { className: "panel-title" }, [
          el("span", { className: "led accent" }),
          el("span", { textContent: "Safety, Hooks, Scripts, Policy & Memory" }),
        ]),
        el("div", { className: "fw-head-right" }, [countTag, refreshBtn]),
      ]),
      tabBar, statusEl, bodyEl,
    ]);
    const api = { panel, refreshAll, selectTab, getState: () => state };
    panel.__fwSafetyHooksApi = api;
    host.append(panel);
    if (cfg.autoLoad !== false) (globalThis.fwWhenShown || ((_, run) => run()))(panel, refreshAll);
    return api;
  }
  const exported = { mount, apiJson, SECTIONS, PANEL_ID };
  if (typeof window !== "undefined") {
    window.__fwSafetyHooksPanel = exported;
    if (typeof document !== "undefined") {
      if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", () => mount());
      else mount();
    }
  }
  if (typeof module !== "undefined" && module.exports) module.exports = exported;
})();
