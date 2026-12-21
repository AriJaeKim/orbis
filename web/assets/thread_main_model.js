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
  let current;
  function show(thread) {
    const id = thread?.id || thread?.thread_id;
    if (id && id !== window.__fwActiveChatThreadId) return;
    current = null;
    field.hidden = true;
    status.textContent = "";
    if (!id || id.includes(":")) return;
    current = thread;
    select.disabled = false;
    select.replaceChildren(new Option("Main model: " + thread.model + " (" + thread.provider + ")", ""));
    const active = document.getElementById("composerFamily")?.options;
    for (const [family, provider] of Object.entries(providers)) {
      if (active?.length && !Array.from(active).some(o => o.value === family)) continue;
      for (const model of window.FW_MODEL_CATALOG?.[family] || []) {
        if (!model || model === "Auto" || (model === thread.model && provider === thread.provider)) continue;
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
    const model = select.value;
    select.disabled = true;
    status.textContent = "Saving...";
    try {
      const { v1Route } = await import("./generated/v1-routes.js");
      const response = await fetch(v1Route("patchThreadsId", id), {
        method: "PATCH", credentials: "same-origin", headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider: providers[family], model })
      });
      const data = await response.json();
      if (!response.ok) throw new Error(data.error?.code || "HTTP " + response.status);
      const saved = data.thread;
      if (saved?.id !== id || saved.provider !== providers[family] || saved.model !== model)
        throw new Error("Unexpected thread response");
      const row = window.__fwAllThreads?.find(t => (t.thread_id || t.id) === id);
      if (row) Object.assign(row, { provider: saved.provider, model });
      if (window.__fwActiveChatThreadId !== id) return;
      show(saved);
      window.__fwSetComposerTarget(family, model, "Auto", { skipSave: true });
      status.textContent = "Saved";
    } catch (error) {
      if (current !== thread) return;
      select.disabled = false;
      select.selectedIndex = 0;
      status.textContent = error.message === "claude_ml_context_excluded"
        ? "Claude is unavailable for ML context (claude_ml_context_excluded)."
        : "Could not save main model: " + error.message;
    }
  });
  window.fwThreadMainModel = { show };
  window.addEventListener("fw:active-thread-changed", () => show());
  show();
})();
