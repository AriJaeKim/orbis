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

  if (typeof module === "object" && module.exports) {
    module.exports = { incidentTitle, incidentDetail };
    return;
  }
  const { mount, el, button, request } = host.FWOperatorPanel;
  const at = (ms) => new Date(ms).toLocaleString();

  mount("scheduleIncidentsPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const note = el("p", "", "setting-desc"), list = el("div");
    content.append(note, list);

    function card(row) {
      const node = el("div");
      node.append(el("strong", incidentTitle(row)), el("p", incidentDetail(row, at), "setting-desc"));
      const update = (label, status, done) => button(label, () => run(async () => {
        const path = V1_ROUTES.patchSchedulesIncidentsId.replace("{id}", encodeURIComponent(row.id));
        await request(path, "PATCH", { status });
        return done;
      }));
      if (row.status === "open") node.append(update("Acknowledge", "acknowledged", "Incident acknowledged"));
      if (row.status !== "resolved") node.append(update("Resolve", "resolved", "Incident resolved"));
      return node;
    }

    let shown;
    return async () => {
      const data = await request(V1_ROUTES.getSchedulesIncidents);
      if (!Array.isArray(data.incidents)) throw new Error("Invalid incident list");
      note.textContent = data.incidents.length
        ? data.unresolved_count + " unresolved"
        : "No schedule incidents recorded.";
      const next = JSON.stringify(data.incidents);
      if (next === shown) return;
      shown = next;
      list.replaceChildren(...data.incidents.map(card));
    };
  });
})(typeof window === "object" ? window : globalThis);
