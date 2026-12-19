// A read-only preview. Chat and Project Prompter both send via the shared composer.
(() => {
  const pending = new WeakMap();
  async function preview(container, id) {
    const ticket = {};
    pending.set(container, ticket);
    container.replaceChildren();
    if (!id) return;
    try {
      const response = typeof window.fwReadThread === "function"
        ? await window.fwReadThread(id)
        : await (async () => {
            const { V1_ROUTES } = window.V1_ROUTES ? { V1_ROUTES: window.V1_ROUTES } : await import("./generated/v1-routes.js");
            return fetch(V1_ROUTES.getThreads + "/" + encodeURIComponent(id), { credentials: "same-origin" });
          })();
      if (!response.ok) throw new Error("Thread unavailable");
      const data = await response.json();
      if (pending.get(container) !== ticket) return;
      const thread = data.thread || data;
      if (thread.id !== id || !Array.isArray(thread.messages)) throw new Error("Invalid thread");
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
  window.fwProjectOrchestrator = { preview };
})();
