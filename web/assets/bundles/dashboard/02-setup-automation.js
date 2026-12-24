  function setupAutomation() {
    const AUTOMATION_TIMEOUT_MS = 15000;
    const panel = $("automationPanel"), form = $("automationEdit"), f = form.elements;
    const output = $("automationOutput");
    const scripts = "/v1/custom-scripts", timers = "/v1/hook-timers";
    let editing;
    const show = data => { output.textContent = JSON.stringify(data, null, 2); };
    async function request(path, method = "GET", body) {
      const response = await fetch(path, {
        signal: AbortSignal.timeout(AUTOMATION_TIMEOUT_MS),
        method, credentials: "same-origin", cache: "no-store", redirect: "error",
        headers: harnessBearer ? harnessHeaders() : { "Content-Type": "application/json" },
        body: body === undefined ? undefined : JSON.stringify(body)
      });
      const text = await response.text();
      if (!response.ok) throw new Error(path + " (" + response.status + ") " + text);
      return text ? JSON.parse(text) : {};
    }
    async function perform(action) {
      panel.inert = true;
      output.textContent = "Working...";
      try { await action(); }
      catch (error) { output.textContent = error.message; }
      finally { panel.inert = false; }
    }
    function button(parent, label, action) {
      const b = document.createElement("button");
      b.type = "button";
      b.className = "mini-btn";
      b.textContent = label;
      b.onclick = () => perform(action);
      parent.append(b);
    }
    function edit(base, row = {}) {
      const timer = base === timers;
      editing = {base, row};
      form.reset();
      $("automationTitle").textContent = (row.id ? "Edit " : "New ") + (timer ? "timer" : "script");
      $("scriptOptions").hidden = $("scriptOptions").disabled = timer;
      $("timerOptions").hidden = $("timerOptions").disabled = !timer;
      const perms = row.permissions || {};
      f.title.value = row.name || "";
      f.description.value = row.description || "";
      f.path.value = row.command || row.path || "";
      f.args.value = JSON.stringify(row.args || row.default_args || []);
      f.directory.value = (timer ? row : perms).working_dir || "";
      f.timeout.required = !!row.id;
      f.timeout.value = (timer ? row : perms).timeout_ms || "";
      f.invocation.value = row.invocation || "direct";
      f.policy.value = perms.policy || "confirm";
      f.enabled.checked = perms.enabled !== false;
      const cadence = row.cadence || {};
      f.kind.value = cadence.kind || "interval";
      f.schedule.value = cadence.interval_secs ?? cadence.delay_secs ?? cadence.expression ?? "";
      f.limit.value = row.max_runs || "";
      f.lifecycle.value = row.status === "active" ? "active" : "paused";
      form.hidden = false;
      show(row);
      f.title.focus();
    }
    function render(base, data) {
      const timer = base === timers;
      const parent = $(timer ? "timerRows" : "scriptRows");
      parent.replaceChildren();
      button(parent, timer ? "+ Timer" : "+ Script", () => edit(base));
      if (!timer) {
        const dirs = document.createElement("div");
        dirs.textContent = "Allowed directories: " + data.allowed_dirs.join(", ");
        parent.append(dirs);
        button(parent, "Edit directories", async () => {
          const value = prompt("Allowed directories (JSON array)", JSON.stringify(data.allowed_dirs));
          if (value === null) { output.textContent = "Cancelled"; return; }
          show(await request(base + "/config", "PUT", {allowed_dirs: JSON.parse(value)}));
          await load(base);
        });
      }
      for (const row of timer ? data.hook_timers : data.scripts) {
        const path = base + "/" + encodeURIComponent(row.id);
        const line = document.createElement("div");
        line.className = "setting-row";
        line.textContent = row.name + " / " + (timer
          ? row.status + " / " + (row.last_status || "No runs")
          : row.permissions.enabled ? row.permissions.policy : "disabled");
        button(line, "Edit", () => edit(base, row));
        button(line, "Run", async () => {
          const body = {};
          if (!timer && row.permissions.policy === "confirm") {
            if (!confirm("Run this script?\n" + JSON.stringify(row, null, 2))) {
              output.textContent = "Cancelled";
              return;
            }
            body.confirmed_revision = row.updated_at_ms;
          }
          const response = await request(path + "/run", "POST", body);
          show(timer ? {message:"Queued. Open Logs to check completion.", response} : response.result);
        });
        if (timer) button(line, "Logs", async () => show(await request(path + "/logs")));
        button(line, "Delete", async () => {
          if (!confirm("Delete " + row.name + "?")) { output.textContent = "Cancelled"; return; }
          await request(path, "DELETE");
          if (editing?.base === base && editing.row.id === row.id) form.hidden = true;
          output.textContent = "Deleted " + row.name;
          await load(base);
        });
        parent.append(line);
      }
    }
    async function load(base) {
      const parent = $(base === timers ? "timerRows" : "scriptRows");
      try { render(base, await request(base)); }
      catch (error) {
        parent.textContent = error.message + (base === timers
          ? " Timers require daemon_hook_timers.enabled in config.json and a daemon restart." : "");
      }
    }
    $("automationRefresh").onclick = () => perform(async () => {
      form.hidden = true;
      await Promise.all([load(scripts), load(timers)]);
      output.textContent = "";
    });
    const fold = panel.closest("details");
    fold.addEventListener("toggle", () => { if (fold.open && form.hidden && !panel.inert) $("automationRefresh").click(); });
    $("automationCancel").onclick = () => { form.hidden = true; };
    form.onsubmit = event => {
      event.preventDefault();
      return perform(async () => {
        const {base, row} = editing, timer = base === timers;
        const args = JSON.parse(f.args.value);
        if (!Array.isArray(args) || args.some(arg => typeof arg !== "string")) {
          throw new Error("Arguments must be a JSON array of strings.");
        }
        const value = {name:f.title.value, description:f.description.value};
        const directory = f.directory.value.trim();
        if (timer) {
          const kind = f.kind.value, input = f.schedule.value.trim();
          const cadence = kind === "cron" ? {kind, expression:input}
            : {kind, [kind === "once" ? "delay_secs" : "interval_secs"]: Number(input)};
          Object.assign(value, {command:f.path.value, args, cadence, status:f.lifecycle.value,
            working_dir:directory || (row.id ? "" : undefined),
            max_runs:f.limit.value ? Number(f.limit.value) : (row.id ? 0 : undefined)});
        } else {
          const permissions = {...row.permissions, policy:f.policy.value, enabled:f.enabled.checked,
            working_dir:directory || null};
          Object.assign(value, {path:f.path.value, invocation:f.invocation.value, default_args:args, permissions});
        }
        const settings = timer ? value : value.permissions;
        if (f.timeout.value) settings.timeout_ms = Number(f.timeout.value);
        else delete settings.timeout_ms;
        const path = row.id ? base + "/" + encodeURIComponent(row.id) : base;
        show(await request(path, row.id ? (timer ? "PATCH" : "PUT") : "POST", value));
        form.hidden = true;
        await load(base);
      });
    };
  }

  function setupHarnesses() {
    const form = $("harnessForm");
    if (!form) return;
    const fields = form.elements;
    const status = $("harnessStatus");
    const list = $("harnessList");
    const add = $("harnessAdd");
    if (!["localhost", "127.0.0.1", "[::1]"].includes(location.hostname)) {
      $("harnessBearer").disabled = $("harnessConnect").disabled = true;
      status.textContent = "Open Orbis on loopback to manage local commands.";
      return;
    }
    function edit(h) {
      fields.slug.readOnly = !!h;
      fields.slug.value = h?.id || "";
      fields.titleText.value = h?.name || "";
      fields.program.value = h?.command || "";
      fields.argv.value = (h?.args || []).join("\n");
      fields.delivery.value = h?.prompt_mode || "stdin";
      fields.modelId.value = h?.default_model || "";
      fields.active.checked = h?.enabled ?? true;
      fields.tools.checked = !!h?.supports_tools;
      form.hidden = false;
      (h ? fields.titleText : fields.slug).focus();
    }
    let registered = new Set();
    function render(rows) {
      registered = new Set(rows.map(row => row.harness.id));
      harnessTargets.clear();
      list.replaceChildren();
      for (const {harness: h, installed} of rows) {
        const key = "harness:" + h.id;
        if (h.enabled) harnessTargets.set(key, h.default_model || "Default");
        const row = document.createElement("div");
        row.className = "setting-row";
        row.style.flexWrap = "wrap";
        const label = document.createElement("span");
        label.textContent = h.name + " (" + h.id + ") " + (installed ? "Installed" : "Not found");
        row.append(label);
        function button(text, action) {
          const b = document.createElement("button");
          b.type = "button";
          b.className = "mini-btn";
          b.textContent = text;
          b.onclick = action;
          row.append(b);
        }
        button("Edit", () => edit(h));
        button(h.enabled ? "Disable" : "Enable", () => request("POST", {...h, enabled: !h.enabled}));
        button("Test", () => request("GET", null, h.id));
        button("Delete", () => {
          if (confirm("Delete harness " + h.id + "?")) request("DELETE", null, h.id);
        });
        list.append(row);
      }
      syncComposerModelCascade(state.composer.provider, state.composer.model, state.composer.effort, {skipSave:true});
      renderFallbackModels();
      window.__fwRefreshModelSheet?.();
    }
    async function request(method, value, id) {
      const panel = $("customHarnessPanel");
      panel.inert = true;
      try {
        const suffix = method === "DELETE" ? "?id=" + encodeURIComponent(id) : "";
        const res = await fetch("/v1/harnesses" + suffix, {
          method, headers: harnessHeaders(), cache: "no-store", redirect: "error",
          body: value ? JSON.stringify(value) : undefined
        });
        if (!res.ok) throw new Error(res.status === 401 ? "Check your private daemon bearer." : "Harness request failed (" + res.status + "). Check the ID, executable and arguments.");
        const {harnesses} = await res.json();
        render(harnesses);
        add.disabled = false;
        if (method !== "GET") form.hidden = true;
        status.textContent = method === "GET" && id
          ? id + (harnesses.find(row => row.harness.id === id)?.installed ? " found." : " not found.")
          : "Connected. Test checks executable presence only.";
      } catch (e) { status.textContent = e.message; }
      finally { panel.inert = false; }
    }
    // An authenticated dashboard may already have read access. Keep the manual
    // bearer connection available when the daemon requires separate authorization.
    fetch("/v1/harnesses", {cache: "no-store", redirect: "error"})
      .then(r => r.ok ? r.json() : null)
      .then(data => {
        if (!harnessBearer && Array.isArray(data?.harnesses)) render(data.harnesses);
      }).catch(() => {});
    $("harnessConnect").onclick = () => {
      harnessBearer = $("harnessBearer").value.trim();
      if (window.fwPrivateFetch) window.fwPrivateFetch.mediaAuthEpoch = {};
      window.fwOpsPanels?.refreshPrivate(); window.fwEstopBanner?.refresh?.();
      mcpPanelController?.refresh();
      $("harnessBearer").value = "";
      add.disabled = true;
      form.hidden = true;
      render([]);
      request("GET");
    };
    add.onclick = () => edit(null);
    $("harnessCancel").onclick = () => { form.hidden = true; };
    form.onsubmit = event => {
      event.preventDefault();
      if (!fields.slug.readOnly && registered.has(fields.slug.value)) {
        status.textContent = "ID already exists. Use Edit to change that harness.";
        return;
      }
      request("POST", {
        id: fields.slug.value, name: fields.titleText.value.trim(), command: fields.program.value.trim(),
        args: fields.argv.value ? fields.argv.value.split("\n") : [], prompt_mode: fields.delivery.value,
        default_model: fields.modelId.value.trim() || null, enabled: fields.active.checked, supports_tools: fields.tools.checked
      });
    };
  }

  const apiProfiles = new Map();
  const instanceIds = new Map();
  window.fwCodexApiProfiles = apiProfiles;
  window.fwSetCodexApiProfiles = (profiles) => {
    apiProfiles.clear();
    for (const p of profiles) {
      if (p.enabled && p.auth_ready && p.installed) {
        const models = [...new Set([...(p.models || []), ...MODEL_CATALOG.Codex, ...(MODEL_CATALOG["Codex API Key"] || [])])];
        apiProfiles.set(p.display_name, { id: p.id, models, ownModels: p.models || [], defaultModel: p.models?.[0] });
      }
    }
    syncComposerModelCascade(state.composer.provider, state.composer.model, state.composer.effort, { skipSave: true });
    renderProvidersModelsSettings();
    window.__fwRefreshModelSheet?.();
  };

  function getActiveComposerProviders() {
    const enabledMap = (typeof state !== "undefined" && state && state.enabledProviders) ? state.enabledProviders : null;
    const list = ["Auto"];
    BUILTIN_COMPOSER_PROVIDERS.forEach((p) => {
      if (p !== "Codex API Key" && (!enabledMap || enabledMap[p] !== false)) list.push(p);
    });
    for (const family of Object.keys(MODEL_CATALOG)) {
      if (!["Gemini", "Codex API Key"].includes(family) && !list.includes(family) && enabledMap?.[family] !== false) list.push(family);
    }
    list.push(...apiProfiles.keys(), ...(window.fwHarnessTargets?.keys() || []));
    if (typeof state !== "undefined" && state && Array.isArray(state.customProviders)) {
      state.customProviders.forEach((cp) => {
        if (cp && typeof cp.name === "string" && cp.name && !list.includes(cp.name)) {
          list.push(cp.name);
        }
      });
    }
    return list;
  }

  function getModelsForProvider(prov) {
    if (window.fwHarnessTargets?.has(prov)) return [window.fwHarnessTargets.get(prov)];
    if (apiProfiles.has(prov)) return apiProfiles.get(prov).models;
    if (MODEL_CATALOG[prov]) return MODEL_CATALOG[prov];
    const custom = getCustomProviderByName(prov);
    if (custom && Array.isArray(custom.models) && custom.models.length > 0) {
      return custom.models;
    }
    return ["Auto"];
  }

  const COMPOSER_EFFORTS = [
    { value: "Auto", label: "Effort: Auto" },
    { value: "Low", label: "Effort: Low" },
    { value: "Medium", label: "Effort: Medium" },
    { value: "High", label: "Effort: High" },
    { value: "XHigh", label: "Effort: XHigh" },
    { value: "Max", label: "Effort: Max" }
  ];

  const LEGACY_COMPOSER_COMPUTERS = {
    "Local PC": true,
    "Worktree": true,
    "Laptop": true,
    "Colab T4": true
  };

  let composerComputerSelection = "Local Host";
  let lastComposerComputerSig = "";

  function normalizeComposerComputer(raw) {
    if (typeof raw !== "string") return "Local Host";
    const cleaned = raw.trim();
    if (!cleaned || LEGACY_COMPOSER_COMPUTERS[cleaned]) return "Local Host";
    return cleaned;
  }

  function normalizeComposerProvider(raw) {
    if (typeof raw !== "string") return "Auto";
    let cleaned = raw.trim();
    if (cleaned === "OpenAI") cleaned = "Codex";
    if (cleaned === "Gemini") cleaned = "Antigravity";
    if (cleaned === "Local Bonsai") cleaned = "Bonsai (Local)";
    if (cleaned === "Local" || cleaned === "Qwen4" || cleaned === "qwen4") return "Local";
    if (cleaned === "Colab" || cleaned === "colab") return "Colab";
    const active = getActiveComposerProviders();
    if (active.includes(cleaned)) return cleaned;
    return "Auto";
  }

  function normalizeComposerEffort(raw, model) {
    if (typeof raw !== "string") return "Auto";
    let cleaned = raw.trim();
    if (cleaned.indexOf("Effort: ") === 0) cleaned = cleaned.slice(8).trim();
    const formatted = formatEffortLabel(cleaned);
    return formatEffortLabel(window.fwPromptEfforts([formatted], model || state.composer?.model)[0]);
  }

  function findFamilyForModel(modelId) {
    const active = getActiveComposerProviders();
    for (let i = 0; i < active.length; i++) {
      const prov = active[i];
      if (prov === "Auto" || window.fwHarnessTargets?.has(prov) || apiProfiles.has(prov)) continue;
      const list = getModelsForProvider(prov);
      if (list.includes(modelId) && modelId !== "Auto" && modelId !== "Default") return prov;
    }
    return "Auto";
  }

  function setComposerComputer(computerVal, opts) {
    const target = normalizeComposerComputer(computerVal);
    composerComputerSelection = target;
    if (typeof state !== "undefined" && state && state.composer) {
      state.composer.computer = target;
    }
    const envEl = $("composerEnv");
    if (envEl) {
      let exists = false;
      for (let i = 0; i < envEl.options.length; i++) {
        if (envEl.options[i].value === target) {
          exists = true;
          break;
        }
      }
      if (!exists) {
        const opt = document.createElement("option");
        opt.value = target;
        opt.textContent = target === "Local Host" ? "● Local Host (Local)" : ("● " + target);
        envEl.appendChild(opt);
        lastComposerComputerSig = "";
      }
      envEl.value = target;
    }
    syncOrbitPrompterFromOverview();
    if (typeof window.__syncComposerTargetPill === "function") {
      window.__syncComposerTargetPill();
    }
    if (!(opts && opts.skipSave)) {
      saveLivePrefs();
    }
  }

