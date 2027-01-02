// Keep the saved thread target and permission ceiling separate from per-turn composer overrides.
(() => {
  const title = document.getElementById("orchPageTitle")?.parentElement
    || document.getElementById("chatsActiveTitle");
  if (!title) return;
  const providers = { Antigravity: "agy", Codex: "codex", Claude: "claude", "Bonsai (Local)": "bonsai" };
  const permissions = [
    ["read_only", "Read only"],
    ["supervised", "Supervised"],
    ["auto_accept_edits", "Auto-accept edits"],
    ["auto", "Auto"],
    ["full_access", "Full access"],
  ];
  const validPermissions = new Set(permissions.map(([value]) => value));
  const select = document.createElement("select");
  select.className = "tool-select";
  select.setAttribute("aria-label", "Main model for this thread");
  select.title = "Change the saved main model for future turns and wakes";
  const permSelect = document.createElement("select");
  permSelect.className = "tool-select";
  permSelect.setAttribute("aria-label", "Permission ceiling for this thread");
  permSelect.title = "Limits tools, delegates and background CLI runs in this thread. "
    + "Until you choose a limit, interactive and background CLI runs use full access "
    + "(except turns receiving X watch posts, which use auto-accept edits), while delegates stay supervised.";
  // Shows a saved state that is not a choice. It cannot be selected.
  const stateOption = new Option("", "");
  stateOption.disabled = true;
  permSelect.add(stateOption);
  for (const [value, label] of permissions) {
    permSelect.add(new Option("Permission: " + label, value));
  }
  const effortSelect = document.createElement("select");
  effortSelect.className = "tool-select";
  effortSelect.setAttribute("aria-label", "Reasoning effort for this thread");
  effortSelect.title = "Saved with this thread and used for its future prompts. Default uses the model's own level.";
  const status = document.createElement("span");
  status.setAttribute("role", "status");
  const field = document.createElement("div");
  field.className = "orch-thread-controls";
  if (field.style) {
    field.style.display = "none";
    field.style.gap = "6px";
    field.style.alignItems = "center";
    field.style.flexWrap = "wrap";
  }
  field.append(select, permSelect, status);
  permSelect.after?.(effortSelect);
  title.after(field);
  const modelFamilies = { agy: /^gemini/i, codex: /^(gpt|codex|o[134])/i,
    claude: /^claude/i, bonsai: /^bonsai/i };
  let modelGen = 0;
  let permGen = 0;
  let modelError = "";
  let permError = "";
  let effortError = "";
  let current;
  // Thread id -> the save in progress: last confirmed level, newest choice and its promise.
  const effortSaves = new Map();
  // The composer's own effort, kept while it shows a thread's saved level.
  let composerOwn;
  const idOf = thread => String(thread?.id || thread?.thread_id || "");
  const activeId = () => String(window.__fwActiveChatThreadId || "");
  const cachedThread = id => window.__fwAllThreads?.find?.(t => String(t?.thread_id || t?.id || "") === id);
  const effortValue = label => {
    const level = String(label ?? "").replace(/^Effort:\s*/i, "").trim().toLowerCase();
    return !level || level === "auto" || level === "default" ? null : level;
  };
  const familyOf = provider => Object.keys(providers).find(f => providers[f] === provider)
    || ({ antigravity: "Antigravity", gemini: "Antigravity" })[provider] || provider || "Auto";
  function effortLabels(thread) {
    const labels = window.fwModelEfforts?.(familyOf(thread?.provider), thread?.model)
      || ["Low", "Medium", "High", "XHigh"];
    return labels.filter(effortValue);
  }
  function savedEffort(id) {
    if (effortSaves.has(id)) return effortSaves.get(id).want;
    return effortValue((idOf(current) === id ? current : cachedThread(id))?.effort);
  }
  // hide() clears current for feeds and unsaved threads, so those keep the composer's own choice.
  const usesSavedEffort = () => Boolean(idOf(current)) && idOf(current) === activeId() && !current.projectControlled;
  function renderEffort() {
    const labels = effortLabels(current);
    const level = savedEffort(idOf(current));
    const options = [new Option("Effort: Default", ""), ...labels.map(l => new Option("Effort: " + l, effortValue(l)))];
    if (level && !labels.some(l => effortValue(l) === level)) {
      const saved = new Option("Effort: " + level + " (not supported, uses default)", level);
      saved.disabled = true;
      options.push(saved);
    }
    effortSelect.replaceChildren(...options);
    effortSelect.value = level || "";
    effortSelect.hidden = Boolean(current?.projectControlled);
  }
  // The composer shows the open thread's level, so one thread's choice never reaches another.
  function syncComposerEffort() {
    const composer = document.getElementById("composerEffort");
    if (!composer || !window.__fwShowComposerEffort) return;
    if (usesSavedEffort()) composerOwn ??= composer.value || "Auto";
    else if (composerOwn === undefined) return;
    const own = composerOwn;
    if (!usesSavedEffort()) composerOwn = undefined;
    window.__fwShowComposerEffort(own);
  }
  function applyEffort(id, level) {
    const row = cachedThread(id);
    if (row) row.effort = level;
    if (idOf(current) !== id) return;
    current.effort = level;
    renderEffort();
    if (activeId() === id) syncComposerEffort();
  }
  async function patchEffort(id, effort) {
    const { v1Route } = await import("./generated/v1-routes.js");
    const response = await fetch(v1Route("patchThreadsId", id), {
      method: "PATCH", credentials: "same-origin", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ effort })
    });
    const data = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(data?.error?.code || "HTTP " + response.status);
    if (data?.thread?.id !== id || effortValue(data.thread.effort) !== effort) throw new Error("Unexpected thread response");
  }
  // Shows the choice at once, saves in order and restores the confirmed level on failure.
  function saveEffort(label) {
    const id = idOf(current);
    if (!id || id !== activeId() || current.projectControlled) return Promise.resolve();
    const want = effortValue(label);
    let save = effortSaves.get(id);
    if (!save && want === savedEffort(id)) return Promise.resolve();
    effortError = "";
    if (save) {
      save.want = want;
    } else {
      save = { confirmed: savedEffort(id), want };
      effortSaves.set(id, save);
      save.done = (async () => {
        let failure;
        while (save.want !== save.confirmed) {
          const next = save.want;
          failure = undefined;
          try {
            await patchEffort(id, next);
            save.confirmed = next;
          } catch (error) {
            failure = error;
            if (save.want === next) break;
          }
        }
        effortSaves.delete(id);
        applyEffort(id, save.confirmed);
        if (idOf(current) !== id || activeId() !== id) return;
        effortError = failure ? "Could not save effort: " + failure.message : "";
        renderStatus(!failure);
      })();
    }
    applyEffort(id, want);
    renderStatus(false);
    return save.done;
  }
  effortSelect.addEventListener("change", () => saveEffort(effortSelect.value));
  function ceilingState(thread) {
    const ceiling = thread?.permission_ceiling;
    const selected = thread?.permission_ceiling_user_selected;
    if (ceiling == null) return "Not reported";
    if (!validPermissions.has(ceiling)) return "Unrecognized: " + ceiling + " (runs Read only)";
    if (ceiling === "supervised" && selected !== true) return "Full Access (default)";
    if (ceiling === "read_only" && selected === false) return "Read only (saved value missing or invalid)";
    return "";
  }
  function renderCeiling(thread) {
    const state = ceilingState(thread);
    stateOption.hidden = !state;
    stateOption.text = state && "Permission: " + state;
    permSelect.value = state ? "" : thread.permission_ceiling;
  }
  function activeError() {
    return [modelError, permError, effortError].filter(Boolean).join(" ");
  }
  function renderStatus(saved) {
    const error = activeError();
    if (select.disabled || permSelect.disabled || effortSaves.has(idOf(current))) {
      status.textContent = error ? "Saving... " + error : "Saving...";
    } else if (error) {
      status.textContent = error;
    } else if (saved) {
      status.textContent = "Saved";
    } else {
      status.textContent = "";
    }
  }
  function hide(switching = false) {
    ++modelGen;
    ++permGen;
    modelError = "";
    permError = "";
    effortError = "";
    current = null;
    field.hidden = true;
    if (field.style) field.style.display = "none";
    select.hidden = false;
    select.disabled = false;
    permSelect.disabled = false;
    status.textContent = "";
    if (!switching) syncComposerEffort();
  }
  function show(thread) {
    const id = thread?.id || thread?.thread_id;
    if (id && id !== window.__fwActiveChatThreadId) return;
    if (!id || id.includes(":") || thread.persisted === false || thread.role === "project_feed") return hide();
    const project = window.FW_PROJECTS_API?.forThread?.(id);
    const projectControlled = (project?.orchestrator_thread_id || project?.mainThreadId) === id
      && (typeof project.target?.provider === "string"
        || ["claude", "codex", "gemini", "local"].includes(project.orchestrator));
    const sameThread = id === (current?.id || current?.thread_id);
    if (!sameThread) {
      modelError = "";
      permError = "";
      effortError = "";
    }
    if (projectControlled) modelError = "";
    const busyModel = select.disabled && sameThread;
    const busyPerm = permSelect.disabled && sameThread;
    if (!busyModel && !busyPerm) renderStatus(false);
    // Thread records omit effort when the default is in use.
    current = { ...(sameThread ? current : {}), ...thread, projectControlled,
      effort: effortSaves.get(id)?.want ?? (effortSaves.has(id) ? null : effortValue(thread.effort)) };
    renderEffort();
    syncComposerEffort();
    if (!busyModel) {
      ++modelGen;
      select.disabled = false;
      select.hidden = projectControlled;
      select.replaceChildren(new Option("Main model: " + current.model + " (" + current.provider + ")", ""));
      const active = document.getElementById("composerFamily")?.options;
      for (const [family, provider] of Object.entries(providers)) {
        if (active?.length && !Array.from(active).some(o => o.value === family)) continue;
        for (const model of window.FW_MODEL_CATALOG?.[family] || []) {
          if (typeof model !== "string" || !modelFamilies[provider].test(model) || (model === current.model && provider === current.provider)) continue;
          const option = new Option(family + " / " + model, model);
          option.dataset.family = family;
          select.add(option);
        }
      }
    }
    if (!busyPerm) {
      ++permGen;
      permSelect.disabled = false;
      renderCeiling(current);
    }
    field.hidden = false;
    if (field.style) field.style.display = "inline-flex";
  }
  select.addEventListener("change", async () => {
    const thread = current;
    const id = thread?.id || thread?.thread_id;
    const family = select.selectedOptions[0]?.dataset.family;
    if (!id || id !== window.__fwActiveChatThreadId || id.includes(":") || !providers[family]) return;
    const request = ++modelGen;
    const model = select.value;
    modelError = "";
    select.disabled = true;
    renderStatus(false);
    try {
      const { v1Route } = await import("./generated/v1-routes.js");
      const response = await fetch(v1Route("patchThreadsId", id), {
        method: "PATCH", credentials: "same-origin", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider: providers[family], model })
      });
      const data = await response.json().catch(() => ({}));
      if (request !== modelGen || window.__fwActiveChatThreadId !== id) return;
      if (!response.ok) throw new Error(data?.error?.code || "HTTP " + response.status);
      const saved = data?.thread;
      if (saved?.id !== id || saved.provider !== providers[family] || saved.model !== model)
        throw new Error("Unexpected thread response");
      const row = window.__fwAllThreads?.find(t => (t.thread_id || t.id) === id);
      if (row) Object.assign(row, { provider: saved.provider, model: saved.model });
      modelError = "";
      select.disabled = false;
      show({ ...current, id, provider: saved.provider, model: saved.model });
      window.__fwSetComposerTarget(family, model, "Auto", { skipSave: true });
      renderStatus(true);
    } catch (error) {
      if (request !== modelGen || window.__fwActiveChatThreadId !== id) return;
      select.disabled = false;
      select.selectedIndex = 0;
      modelError = error.message === "claude_ml_context_excluded"
        ? "Claude is unavailable for ML context (claude_ml_context_excluded)."
        : "Could not save main model: " + error.message;
      renderStatus(false);
    }
  });
  permSelect.addEventListener("change", async () => {
    const thread = current;
    const id = thread?.id || thread?.thread_id;
    const nextCeiling = permSelect.value;
    if (!id || id !== window.__fwActiveChatThreadId || id.includes(":") || !validPermissions.has(nextCeiling)) return;
    const request = ++permGen;
    permError = "";
    permSelect.disabled = true;
    renderStatus(false);
    try {
      const { v1Route } = await import("./generated/v1-routes.js");
      const response = await fetch(v1Route("patchThreadsId", id), {
        method: "PATCH", credentials: "same-origin", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ permission_ceiling: nextCeiling })
      });
      const data = await response.json().catch(() => ({}));
      if (request !== permGen || window.__fwActiveChatThreadId !== id) return;
      if (!response.ok) throw new Error(data?.error?.code || "HTTP " + response.status);
      const saved = data?.thread;
      if (saved?.id !== id || saved.permission_ceiling !== nextCeiling)
        throw new Error("Unexpected thread response");
      const row = window.__fwAllThreads?.find(t => (t.thread_id || t.id) === id);
      const ceiling = {
        permission_ceiling: saved.permission_ceiling,
        permission_ceiling_user_selected: saved.permission_ceiling_user_selected,
      };
      if (row) Object.assign(row, ceiling);
      permError = "";
      permSelect.disabled = false;
      show({ ...current, id, ...ceiling });
      renderStatus(true);
    } catch (error) {
      if (request !== permGen || window.__fwActiveChatThreadId !== id) return;
      permSelect.disabled = false;
      renderCeiling(current);
      permError = error.message === "runtime_mode_ceiling_exceeded"
        ? "Blocked by managed policy ceiling (runtime_mode_ceiling_exceeded)."
        : "Could not save permission: " + error.message;
      renderStatus(false);
    }
  });
  window.fwThreadMainModel = {
    show,
    saveEffort,
    // Labels and level for the composer's effort list. Undefined when it keeps its own value.
    composerEffort() {
      if (!usesSavedEffort()) return undefined;
      return { level: savedEffort(activeId()), labels: ["Auto", ...effortLabels(current)] };
    },
    composerOwnEffort: () => composerOwn,
    pendingEffort(id) {
      const done = effortSaves.get(String(id || ""))?.done;
      const queued = window.__fwPendingOfflinePrompts?.[0];
      if (!done || !queued?.sending || queued.id !== window.__fwActivePromptId) return done;
      // Some routing fields are read only after the effort save completes.
      const route = window.__fwComposerSnapshot().route;
      return done.then(() => {
        if (window.__fwComposerSnapshot().route !== route) {
          throw Error("Routing changed. Restore the original settings before retrying.");
        }
      });
    },
    // A saved thread's level is applied by the daemon, which also drops one its model lacks.
    promptEffort(id, chosen) {
      const key = String(id || "");
      if (!key || key.includes(":")) return { effort: chosen, saved: false };
      const row = cachedThread(key);
      if (row?.persisted === false) return { effort: row.effort || chosen, saved: Boolean(row.effort) };
      if (row?.role === "project_feed" || (idOf(current) === key && current.projectControlled)) {
        return { effort: chosen, saved: false };
      }
      return { effort: "Auto", saved: Boolean(savedEffort(key)) };
    },
  };
  window.addEventListener("fw:active-thread-changed", event => {
    const active = event?.detail?.threadKey ?? window.__fwActiveChatThreadId;
    if (active === (current?.id || current?.thread_id)) return;
    // Show the cached thread now. Its history load refreshes it.
    const row = cachedThread(String(active || ""));
    const cached = Boolean(row?.provider && row.model) && String(active) === activeId();
    hide(cached);
    if (cached) show(row);
  });
  show();
})();
