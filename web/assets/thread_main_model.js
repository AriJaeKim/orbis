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
  const status = document.createElement("span");
  status.setAttribute("role", "status");
  const field = document.createElement("div");
  if (field.style) {
    field.style.display = "none";
    field.style.gap = "6px";
    field.style.alignItems = "center";
    field.style.flexWrap = "wrap";
  }
  field.append(select, permSelect, status);
  title.after(field);
  const modelFamilies = { agy: /^gemini/i, codex: /^(gpt|codex|o[134])/i,
    claude: /^claude/i, bonsai: /^bonsai/i };
  let modelGen = 0;
  let permGen = 0;
  let modelError = "";
  let permError = "";
  let current;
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
    if (modelError && permError) return modelError + " " + permError;
    return modelError || permError;
  }
  function renderStatus(saved) {
    const error = activeError();
    if (select.disabled || permSelect.disabled) {
      status.textContent = error ? "Saving... " + error : "Saving...";
    } else if (error) {
      status.textContent = error;
    } else if (saved) {
      status.textContent = "Saved";
    } else {
      status.textContent = "";
    }
  }
  function hide() {
    ++modelGen;
    ++permGen;
    modelError = "";
    permError = "";
    current = null;
    field.hidden = true;
    if (field.style) field.style.display = "none";
    select.hidden = false;
    select.disabled = false;
    permSelect.disabled = false;
    status.textContent = "";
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
    }
    if (projectControlled) modelError = "";
    const busyModel = select.disabled && sameThread;
    const busyPerm = permSelect.disabled && sameThread;
    if (!busyModel && !busyPerm) renderStatus(false);
    current = { ...(sameThread ? current : {}), ...thread };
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
  window.fwThreadMainModel = { show };
  window.addEventListener("fw:active-thread-changed", event => {
    const active = event?.detail?.threadKey ?? window.__fwActiveChatThreadId;
    if (active !== (current?.id || current?.thread_id)) hide();
  });
  show();
})();
