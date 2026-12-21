// Keep the saved thread target separate from per-turn composer overrides.
(() => {
  const title = document.getElementById("orchPageTitle")?.parentElement
    || document.getElementById("chatsActiveTitle");
  if (!title) return;
  const providers = { Antigravity: "agy", Codex: "codex", Claude: "claude", "Bonsai (Local)": "bonsai" };
  const select = document.createElement("select");
  select.className = "tool-select";
  select.setAttribute("aria-label", "Main model for this thread");
  select.title = "Change the saved main model for future turns and wakes";
  const status = document.createElement("span");
  status.setAttribute("role", "status");
  const field = document.createElement("div");
  field.append(select, status);
  title.after(field);
  const modelFamilies = { agy: /^gemini/i, codex: /^(gpt|codex|o[134])/i,
    claude: /^claude/i, bonsai: /^bonsai/i };
  let generation = 0;
  let current;
  function hide() {
    ++generation;
    current = null;
    field.hidden = true;
    select.disabled = false;
    status.textContent = "";
  }
  function show(thread) {
    const id = thread?.id || thread?.thread_id;
    if (id && id !== window.__fwActiveChatThreadId) return;
    if (!id || id.includes(":") || thread.persisted === false || thread.role === "project_feed") return hide();
    const project = window.FW_PROJECTS_API?.forThread?.(id);
    if ((project?.orchestrator_thread_id || project?.mainThreadId) === id
        && (typeof project.target?.provider === "string"
          || ["claude", "codex", "gemini", "local"].includes(project.orchestrator))) return hide();
    if (select.disabled && id === (current?.id || current?.thread_id)) return;
    ++generation;
    status.textContent = "";
    current = thread;
    select.disabled = false;
    select.replaceChildren(new Option("Main model: " + thread.model + " (" + thread.provider + ")", ""));
    const active = document.getElementById("composerFamily")?.options;
    for (const [family, provider] of Object.entries(providers)) {
      if (active?.length && !Array.from(active).some(o => o.value === family)) continue;
      for (const model of window.FW_MODEL_CATALOG?.[family] || []) {
        if (typeof model !== "string" || !modelFamilies[provider].test(model) || (model === thread.model && provider === thread.provider)) continue;
        const option = new Option(family + " / " + model, model);
        option.dataset.family = family;
        select.add(option);
      }
    }
    field.hidden = false;
  }
  select.addEventListener("change", async () => {
    const thread = current;
    const id = thread?.id || thread?.thread_id;
    const family = select.selectedOptions[0]?.dataset.family;
    if (!id || id !== window.__fwActiveChatThreadId || id.includes(":") || !providers[family]) return;
    const request = ++generation;
    const model = select.value;
    select.disabled = true;
    status.textContent = "Saving...";
    try {
      const { v1Route } = await import("./generated/v1-routes.js");
      const response = await fetch(v1Route("patchThreadsId", id), {
        method: "PATCH", credentials: "same-origin", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider: providers[family], model })
      });
      const data = await response.json().catch(() => ({}));
      if (request !== generation || window.__fwActiveChatThreadId !== id) return;
      if (!response.ok) throw new Error(data?.error?.code || "HTTP " + response.status);
      const saved = data?.thread;
      if (saved?.id !== id || saved.provider !== providers[family] || saved.model !== model)
        throw new Error("Unexpected thread response");
      const row = window.__fwAllThreads?.find(t => (t.thread_id || t.id) === id);
      if (row) Object.assign(row, { provider: saved.provider, model });
      select.disabled = false;
      show(saved);
      window.__fwSetComposerTarget(family, model, "Auto", { skipSave: true });
      status.textContent = "Saved";
    } catch (error) {
      if (request !== generation || window.__fwActiveChatThreadId !== id) return;
      select.disabled = false;
      select.selectedIndex = 0;
      status.textContent = error.message === "claude_ml_context_excluded"
        ? "Claude is unavailable for ML context (claude_ml_context_excluded)."
        : "Could not save main model: " + error.message;
    }
  });
  window.fwThreadMainModel = { show };
  window.addEventListener("fw:active-thread-changed", event => {
    const active = event?.detail?.threadKey ?? window.__fwActiveChatThreadId;
    if (active !== (current?.id || current?.thread_id)) hide();
  });
  show();
})();
