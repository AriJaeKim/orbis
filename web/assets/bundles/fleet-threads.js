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
