/* Settings → Schedule Incidents: failing schedules, with acknowledge and resolve. */
(function (host) {
  "use strict";
  const KINDS = { failure: "Run failed", timeout: "Timed out", monitor_failure: "Monitor keeps failing", stalled: "Stalled" };

  /** "Name · Timed out · 3 failures", from daemon values only. */
  function incidentTitle(row) {
    const count = row.failure_count === 1 ? "1 failure" : row.failure_count + " failures";
    return [row.schedule_name || row.schedule_id, KINDS[row.kind] || "Failed", count].join(" · ");
  }

  /** What happened when, and how it ended. `at` formats a millisecond timestamp. */
  function incidentDetail(row, at) {
    const parts = ["Opened " + at(row.opened_at_ms), "last failure " + at(row.last_failure_at_ms)];
    if (row.reason) parts.push("reason: " + row.reason.replaceAll("_", " "));
    if (row.status === "resolved") {
      parts.push((row.resolution === "recovered" ? "recovered " : "resolved by hand ") + at(row.resolved_at_ms));
    } else if (row.status === "acknowledged") {
      parts.push("acknowledged " + at(row.acknowledged_at_ms));
    }
    return parts.join(" · ");
  }

  const at = (ms) => (typeof ms === "number" && Number.isFinite(ms) ? new Date(ms).toLocaleString() : "at an unknown time");

  /** Build the card in `content` and return the function that reloads it. */
  function incidentsPanel(content, run, { el, button, request }, V1_ROUTES) {
    const note = el("p", "", "setting-desc"), list = el("div");
    content.append(note, list);

    function card(row) {
      const node = el("div");
      node.append(el("strong", incidentTitle(row)), el("p", incidentDetail(row, at), "setting-desc"));
      const update = (label, status, done) => button(label, () => run(async () => {
        const path = V1_ROUTES.patchSchedulesIncidentsId.replace("{id}", encodeURIComponent(row.id));
        await request(path, "PATCH", { status });
        await refresh();
        return done;
      }));
      if (row.status === "open") node.append(update("Acknowledge", "acknowledged", "Incident acknowledged"));
      if (row.status !== "resolved") node.append(update("Resolve", "resolved", "Incident resolved"));
      return node;
    }

    let shown;
    async function refresh() {
      const data = await request(V1_ROUTES.getSchedulesIncidents);
      if (!Array.isArray(data.incidents)) throw new Error("Invalid incident list");
      const unresolved = typeof data.unresolved_count === "number"
        ? data.unresolved_count
        : data.incidents.filter((row) => row.status !== "resolved").length;
      note.textContent = data.incidents.length
        ? unresolved + " unresolved"
        : "No schedule incidents recorded.";
      const next = JSON.stringify(data.incidents);
      if (next === shown) return;
      shown = next;
      list.replaceChildren(...data.incidents.map(card));
    }
    return refresh;
  }

  if (typeof module === "object" && module.exports) {
    module.exports = { incidentTitle, incidentDetail, incidentsPanel };
    return;
  }
  host.FWOperatorPanel.mount("scheduleIncidentsPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    return incidentsPanel(content, run, host.FWOperatorPanel, V1_ROUTES);
  });
})(typeof window === "object" ? window : globalThis);
