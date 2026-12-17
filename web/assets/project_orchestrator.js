// A read-only preview. Chat and Project Prompter both send via the shared composer.
(() => {
  const pending = new WeakMap();
  async function preview(container, id) {
    const ticket = {};
    pending.set(container, ticket);
    container.replaceChildren();
    if (!id) return;
    try {
      const external = id.startsWith("t3:");
      const response = external ? await fetch(await bridgePath(id), { credentials: "same-origin", cache: "no-store" })
        : typeof window.fwReadThread === "function"
        ? await window.fwReadThread(id)
        : await (async () => {
            const routes = window.V1_ROUTES || (await import("./generated/v1-routes.js")).V1_ROUTES;
            return fetch(routes.getThreads + "/" + encodeURIComponent(id), { credentials: "same-origin" });
          })();
      if (!response.ok) throw new Error("Thread unavailable");
      const data = await response.json();
      if (pending.get(container) !== ticket) return;
      const thread = data.thread || data;
      if (thread.id !== (external ? id.slice(3) : id) || !Array.isArray(thread.messages)) throw new Error("Invalid thread");
      for (const message of thread.messages.slice(-5)) {
        const row = document.createElement("div");
        row.className = "fw-proj-row";
        const label = document.createElement("strong");
        label.textContent = message.role === "assistant" ? "Orchestrator" : message.role;
        const content = document.createElement("div");
        content.className = "fw-proj-row-main fw-md";
        if (window.fwRenderRichText) window.fwRenderRichText(content, message.content);
        else content.textContent = message.content;
        row.append(label, content);
        container.append(row);
      }
    } catch {
      if (pending.get(container) === ticket) container.textContent = "Could not load the Orchestrator conversation.";
    }
  }
  async function bridgePath(id) {
    const routes = window.V1_ROUTES || (await import("./generated/v1-routes.js")).V1_ROUTES;
    return routes.getIntegrationsT3 + "/threads/" + encodeURIComponent(id.slice(3));
  }
  async function send(id, message) {
    const response = await fetch((await bridgePath(id)) + "/send", {
      method: "POST", credentials: "same-origin", headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ message })
    });
    if (!response.ok || (await response.json()).accepted !== true) throw new Error("T3 did not confirm delivery.");
    return { ok: true, accepted: true, provider: "T3" };
  }
  function ordered(project, threads) {
    const id = project.orchestrator_thread_id;
    const rows = new Map(project.threads.map(t => [t.thread_id || t.id, { ...t, id: t.thread_id || t.id }]));
    for (const t of threads) {
      const key = t.thread_id || t.id;
      if (key && (t.project_id === project.id || key === id || rows.has(key))) rows.set(key, { ...t, id: key });
    }
    const rest = [...rows.values()].filter(t => t.id !== id);
    if (!id) return rest;
    const lead = rows.get(id);
    return [{ id, title: lead?.title || project.name, role: "Project Orchestrator", status: lead?.detached ? "detached" : "linked" }, ...rest];
  }
  window.fwProjectOrchestrator = { preview, send, ordered };
})();
