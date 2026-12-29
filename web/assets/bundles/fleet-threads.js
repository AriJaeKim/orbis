(function () {
  "use strict";
  const root = document.getElementById("fleetThreads");
  const tab = document.getElementById("tab-fleet");
  if (!root || !tab) return;
  const { el, request } = window.FWOperatorPanel;
  const POLL_MS = 5000;
  const TIMEOUT_MS = 10000;
  const stale = el("p", "Refreshing network activity. Showing previous results.", "section-sub");
  stale.setAttribute("role", "status");
  let rendered;
  function unavailable() {
    if (rendered === null) return;
    rendered = null;
    root.textContent = "Network activity unavailable.";
  }
  let pending;
  let timer;

  function computer(host) {
    const group = el("section", null, "stack");
    const heading = el("h3", null, "panel-title");
    const badge = el("span", host.host_name, "tag mono");
    badge.dataset.hostName = host.host_name;
    group.setAttribute("aria-label", host.host_name);
    const rows = host.status === "online" && Array.isArray(host.threads) ? host.threads : null;
    heading.append(badge, el("span", host.status, rows ? "tag ok" : "tag"));
    if (host.is_local) heading.append(el("span", "This computer", "section-sub"));
    if (rows) {
      heading.append(el("span", host.partial ? "Partial results" : rows.length + " active", "section-sub fleet-activity-count"));
    }
    group.append(heading);
    for (const row of rows || []) {
      const item = el("div", null, "fleet-activity-row");
      item.append(el("span", row.status, "tag mono"), el("strong", row.title || row.thread_id),
        el("span", row.model || row.provider || "Model unknown", "section-sub mono"));
      if (row.current_activity && row.current_activity !== row.title) {
        item.append(el("div", row.current_activity, "section-sub"));
      }
      group.append(item);
    }
    return group;
  }

  function cancel() {
    clearTimeout(timer);
    const controller = pending;
    pending = null;
    controller?.abort();
  }

  function pause() {
    cancel();
    if (!root.querySelector("section") || stale.isConnected) return;
    rendered = undefined;
    root.prepend(stale);
    root.querySelectorAll(".fleet-activity-count").forEach(node => node.remove());
    root.querySelectorAll(".tag.ok").forEach(node => node.classList.remove("ok"));
  }

  async function refresh() {
    if (document.hidden || !tab.classList.contains("is-active")) return pause();
    if (pending) return;
    const controller = new AbortController();
    pending = controller;
    timer = setTimeout(() => {
      cancel();
      unavailable();
    }, TIMEOUT_MS);
    try {
      const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
      if (pending !== controller) return;
      const data = await request(V1_ROUTES.getFleetThreads, "GET", undefined, controller.signal);
      if (pending !== controller) return;
      const key = JSON.stringify(data);
      if (key === rendered) return;
      const groups = data.hosts.map(computer);
      if (!groups.length) throw new Error();
      if (data.links_available === false) groups.push(el("p", "Linked computers unavailable."));
      root.replaceChildren(...groups);
      rendered = key;
    } catch {
      if (pending === controller) unavailable();
    } finally {
      if (pending === controller) {
        clearTimeout(timer);
        pending = null;
      }
    }
  }

  new MutationObserver(refresh).observe(tab, { attributes: true, attributeFilter: ["class"] });
  // fwVisibleInterval schedules the next read on resume. Invalidate the old one immediately.
  document.addEventListener("visibilitychange", () => { if (document.hidden) pause(); });
  fwVisibleInterval(refresh, POLL_MS);
  refresh();
})();

// A sibling of the local list: remote IDs must never enter local selection,
// pin/archive, prompt, or keyboard handlers.
(function () {
  "use strict";
  const list = document.getElementById("chatsThreadList");
  const tab = document.getElementById("tab-overview");
  if (!list || !tab) return;
  const { el, button, request } = window.FWOperatorPanel;
  const root = el("div");
  root.setAttribute("role", "group");
  root.setAttribute("aria-label", "Linked computers");
  root.style.cssText = "overflow:auto;max-height:32vh;overflow-wrap:anywhere";
  list.before(root);
  const search = document.getElementById("chatsRagSearchInput");
  const filters = document.getElementById("chatsFilterChips");
  let hosts, routes, pending, previous, selected;
  const collapsed = new Set();
  function visible() {
    return !document.hidden && tab.classList.contains("is-active") && !list.hidden;
  }

  function render() {
    const filter = filters?.querySelector(".is-active")?.dataset.chatFilter || "all";
    const query = search?.value.trim().toLowerCase() || "";
    root.hidden = list.hidden || ["scheduled", "archived"].includes(filter);
    if (root.hidden) return;
    const signature = JSON.stringify([hosts, filter, query]);
    if (previous === signature) return;
    previous = signature;
    const groups = [];
    for (const host of hosts || []) {
      const group = el("details");
      group.open = !collapsed.has(host.host_id);
      group.ontoggle = () => {
        if (!group.isConnected) return;
        if (group.open) collapsed.delete(host.host_id);
        else collapsed.add(host.host_id);
      };
      const summary = el("summary");
      const badge = el("span", host.host_name, "tag mono");
      badge.dataset.hostName = host.host_name;
      badge.title = host.host_id;
      summary.append(badge);
      group.append(summary);
      let count = 0;
      if (host.status === "online") {
        for (const row of [...host.threads, ...(host.recent || [])]) {
          if (!["daemon", "t3"].includes(row?.source) || !row.thread_id ||
              (filter === "running" && row.status === "recent") ||
              (filter === "completed" && row.status !== "recent") ||
              (filter === "t3" && row.source !== "t3") ||
              ![host.host_name, row.title, row.provider, row.model].join(" ").toLowerCase().includes(query)) continue;
          const item = button("", () => inspect(host, row));
          item.className = "fw-chats-thread-item";
          item.append(el("span", row.status + " · " + row.source, "section-sub"),
            el("span", row.title || row.thread_id, "fw-chats-thread-title"));
          group.append(item);
          count++;
        }
      }
      summary.append(el("span", " " + (host.status !== "online" ? host.status :
        host.partial ? "Partial results" : count === 1 ? "1 chat" : count + " chats"), "section-sub"));
      groups.push(group);
    }
    if (hosts === null) groups.push(el("small", "Linked computers unavailable."));
    root.replaceChildren(...groups);
  }

  function inspect(host, row) {
    const dialog = el("dialog", null, "fw-peer-chat-dialog");
    dialog.style.cssText = "width:min(40rem,90vw);max-height:85vh;overflow:auto;overflow-wrap:anywhere;background:var(--bg,#131314);color:var(--ink,#e8eaed)";
    dialog.setAttribute("aria-label", "Remote conversation on " + host.host_name);
    const target = { peer_id: host.peer_id ?? host.host_id, source: row.source, thread_id: row.thread_id };
    const history = el("div");
    history.style.cssText = "white-space:pre-wrap;overflow:auto;max-height:45vh";
    const status = el("p");
    status.setAttribute("role", "status");
    const draft = el("textarea");
    draft.setAttribute("aria-label", "Follow-up");
    draft.placeholder = "Follow-up";
    draft.style.width = "100%";
    draft.maxLength = 4096;
    const send = button("Send to " + host.host_name, submit);
    const reload = button("Refresh", load);
    const unavailableHistory = "History unavailable. Check peer access.";
    let attempt, busy = false, loaded = false;
    function update() {
      const online = hosts?.some(h => h.host_id === host.host_id && h.status === "online");
      draft.disabled = busy || !online || !loaded;
      send.disabled = draft.disabled || !draft.value.trim();
      reload.disabled = busy || !online;
      if (!online) {
        loaded = false;
        history.textContent = unavailableHistory;
      }
    }
    selected = update;
    draft.oninput = update;
    async function proxy(payload) {
      const data = await request(routes.postPeers + "?scope=thread_proxy", "POST", payload, AbortSignal.timeout(25000));
      if (data.thread_id !== target.thread_id || data.source !== target.source) throw new Error("Unexpected thread");
      return data;
    }
    async function load() {
      busy = true;
      loaded = false;
      history.textContent = "Loading...";
      update();
      try {
        const { messages } = await proxy(target);
        const rows = messages.map(m => {
          if (!["assistant", "user"].includes(m.role) || typeof m.content !== "string") throw new Error();
          const line = el("p");
          line.append(el("strong", m.role), "\n" + m.content + (m.truncated ? "…" : ""));
          return line;
        });
        history.replaceChildren(...rows);
        if (!rows.length) history.textContent = "No recent text messages.";
        history.scrollTop = history.scrollHeight;
        loaded = true;
      } catch {
        history.textContent = unavailableHistory;
      } finally {
        busy = false;
        update();
      }
    }
    async function submit() {
      if (send.disabled || row.source !== "t3") return;
      busy = true;
      update();
      const message = draft.value.trim();
      status.textContent = "Sending...";
      try {
        if (attempt?.message !== message) attempt = { message, client_request_id: crypto.randomUUID() };
        if ((await proxy({ ...target, ...attempt })).accepted !== true) throw new Error();
        status.textContent = "Accepted on " + host.host_name;
        draft.value = "";
        attempt = null;
        if (dialog.isConnected) await load();
      } catch {
        status.textContent = "Delivery unconfirmed. Check peer access and refresh history before retrying.";
      } finally {
        busy = false;
        update();
      }
    }
    dialog.append(button("Close", () => dialog.close()), el("h3", host.host_name + " · " + (row.title || row.thread_id)),
      el("span", row.source === "t3" ? "Recent history" : "Recent history · Read-only", "section-sub"), reload, history);
    if (row.source === "t3") dialog.append(draft, send);
    dialog.append(status);
    dialog.onclose = () => { if (selected === update) selected = null; dialog.remove(); };
    document.body.append(dialog);
    dialog.showModal();
    load();
  }

  async function refresh() {
    if (!visible()) {
      pending?.abort();
      pending = null;
      return;
    }
    if (pending) return;
    const controller = pending = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 10000);
    try {
      routes ||= (await import("/assets/generated/v1-routes.js")).V1_ROUTES;
      const data = await request(routes.getFleetThreads, "GET", undefined, controller.signal);
      if (pending !== controller) return;
      if (data.links_available === false) throw new Error();
      hosts = data.hosts.filter(h => h?.is_local === false && h.host_id && h.host_name &&
        (h.peer_id === undefined || h.peer_id === h.host_id) &&
        (h.status !== "online" || (Array.isArray(h.threads) && Array.isArray(h.recent ?? []))));
    } catch {
      if (pending !== controller) return;
      hosts = null;
    } finally {
      clearTimeout(timeout);
      if (pending === controller) {
        pending = null;
        render();
        selected?.();
      }
    }
  }
  search?.addEventListener("input", render);
  if (filters) new MutationObserver(render).observe(filters, { subtree: true, attributes: true, attributeFilter: ["class"] });
  new MutationObserver(() => { render(); refresh(); }).observe(list, { attributes: true, attributeFilter: ["hidden"] });
  new MutationObserver(refresh).observe(tab, { attributes: true, attributeFilter: ["class"] });
  document.addEventListener("visibilitychange", refresh);
  fwVisibleInterval(refresh, 15000);
  refresh();
})();
