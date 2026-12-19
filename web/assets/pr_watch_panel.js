(function (host) {
  "use strict";
  const {mount, el, button, request} = host.FWOperatorPanel;
  function logText(data) {
    const lines = [];
    if (data.checks != null) lines.push(data.checks);
    if (data.truncated) lines.push("[truncated]");
    for (const run of data.runs) {
      lines.push("Run " + run.run_id, run.error || run.log || "No failed steps");
      if (run.truncated) lines.push("[truncated]");
    }
    if (data.omitted_runs) lines.push("Omitted runs: " + data.omitted_runs);
    return lines.join("\n") || "No failure logs returned";
  }
  mount("prWatchPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const form = el("form"), label = el("label", "GitHub pull request URL");
    const url = el("input", null, "tool-select");
    url.type = "url";
    url.required = true;
    label.append(url);
    form.append(label, el("button", "Watch PR", "tool-btn"));
    const rows = el("div");
    const linkForm = el("form"), linkUrl = el("input", null, "tool-select"), linkThread = el("input", null, "tool-select");
    linkUrl.type = "url";
    linkUrl.required = linkThread.required = true;
    linkUrl.placeholder = "GitHub pull request URL";
    linkThread.placeholder = "Thread ID";
    linkForm.append(el("strong", "Thread PR links"), linkUrl, linkThread, el("button", "Link PR", "tool-btn"));
    const links = el("div");
    const capability = el("p");
    form.hidden = true;
    let enabled;
    const toggle = button("Enable PR Watch", () => run(async () => {
      const next = !enabled;
      const saved = await request(V1_ROUTES.putPrsSettings, "PUT", {enabled: next});
      if (saved.enabled !== next) throw new Error("PR Watch change unconfirmed. Refresh to verify.");
      await refresh();
      return next ? "PR Watch enabled" : "PR Watch disabled";
    }));
    toggle.hidden = true;
    content.append(capability, toggle, form, rows, linkForm, links);
    linkForm.addEventListener("submit", event => {
      event.preventDefault();
      run(async () => {
        const result = await request(V1_ROUTES.postPrsLinks, "POST",
          {url: linkUrl.value.trim(), thread_id: linkThread.value.trim()});
        linkUrl.value = "";
        await refresh();
        return "Linked " + result.url + " to " + result.thread_id;
      });
    });
    function linkRow(link) {
      const id = link.id;
      if (!/^prl_[a-f0-9]+$/.test(id)) throw new Error("Invalid link identifier");
      const name = link.repository + " #" + link.number;
      const row = el("p", [name, link.title, link.thread_id, link.state || "state unknown",
        link.last_event && "last " + link.last_event, link.watching ? "watching" : "not watching"]
        .filter(Boolean).join(" · "));
      row.append(button("Remove link", () => run(async () => {
        if (!host.confirm("Remove the link from " + link.thread_id + " to " + name + "?")) return "Link kept";
        await request(V1_ROUTES.deletePrsLinksId.replace("{id}", encodeURIComponent(id)), "DELETE");
        await refresh();
        return "Removed link to " + name;
      })));
      return row;
    }
    form.addEventListener("submit", event => {
      event.preventDefault();
      run(async () => {
        const result = await request(V1_ROUTES.postPrsWatch, "POST",
          host.FWOperatorPanel.prWatchBody(url.value.trim()));
        url.value = "";
        await refresh();
        return result.watching ? "Watching " + result.url : "PR is already closed or merged";
      });
    });
    const cards = new Map();
    function cardFor(watch) {
      const id = watch.id;
      if (!/^pr_[a-zA-Z0-9_-]+$/.test(id)) throw new Error("Invalid watch identifier");
      const card = el("article"), title = el("strong"), status = el("p"), failures = el("p");
      const logs = el("pre"), controls = el("div");
      logs.hidden = true;
      const name = watch.repository + " #" + watch.number;
      const show = button("Failure logs", () => run(async () => {
        logs.hidden = true;
        const result = await request(V1_ROUTES.getPrsIdCiLogs.replace("{id}", encodeURIComponent(id)));
        logs.textContent = logText(result);
        logs.hidden = false;
        return "Logs loaded for " + name;
      }));
      const rerun = button("Rerun failed jobs", () => run(async () => {
        if (!host.confirm("Rerun failed GitHub Actions jobs for " + name + "?")) return "Rerun canceled";
        const result = await request(V1_ROUTES.postPrsIdCiRerun.replace("{id}", encodeURIComponent(id)), "POST", {});
        await refresh();
        const errors = result.errors.map(item => item.run_id + " · " + item.error);
        return ["Rerun requested for " + result.rerun.join(", "), ...errors].join(" · ");
      }));
      const remove = button("Stop watching", () => run(async () => {
        if (!host.confirm("Stop watching " + name + "?")) return "Watch retained";
        await request(V1_ROUTES.deletePrsWatchId.replace("{id}", encodeURIComponent(id)), "DELETE");
        await refresh();
        return "Stopped watching " + name;
      }));
      controls.append(show, rerun, remove);
      card.append(title, status, failures, controls, logs);
      let head;
      return {card, update(row) {
        const snapshot = row.snapshot || {}, ci = snapshot.checks;
        if (head !== snapshot.head_sha) {
          logs.hidden = true;
          logs.textContent = "";
          head = snapshot.head_sha;
        }
        title.textContent = [name, snapshot.title, row.thread_id].filter(Boolean).join(" · ");
        const checks = ci ? [ci.overall, ci.passed + " passed", ci.pending + " pending",
          ci.failed + " failed", ci.skipped + " skipped"].join(" · ") : "CI unknown";
        status.textContent = [snapshot.state, head, checks, "Last poll " + (row.last_polled_at || "unknown"),
          row.last_error && "Poll failed: " + row.last_error].filter(Boolean).join(" · ");
        failures.textContent = (snapshot.failed_checks || []).join(", ");
        rerun.disabled = !snapshot.failed_runs?.length;
      }};
    }
    async function refresh() {
      const runtime = await request(V1_ROUTES.getCapabilities).catch(() => null);
      const prs = runtime?.runtime?.prs;
      enabled = prs?.enabled;
      toggle.hidden = prs?.configurable !== true || typeof enabled !== "boolean";
      toggle.textContent = enabled ? "Disable PR Watch" : "Enable PR Watch";
      const disabled = prs?.status === "disabled";
      capability.textContent = prs?.setup_hint || (prs?.status === "active" ?
        "Daemon polling active" : "Polling status unknown");
      form.hidden = disabled;
      linkForm.hidden = disabled;
      if (disabled) {
        rows.replaceChildren();
        links.replaceChildren();
        cards.clear();
        return;
      }
      const data = await request(V1_ROUTES.getPrs);
      if (!Array.isArray(data.watches)) throw new Error("Invalid watch list");
      const active = new Set(data.watches.map(row => row.id));
      for (const [id, entry] of cards) {
        if (!active.has(id)) {
          entry.card.remove();
          cards.delete(id);
        }
      }
      if (!cards.size) rows.replaceChildren();
      for (const row of data.watches) {
        if (!cards.has(row.id)) {
          const entry = cardFor(row);
          cards.set(row.id, entry);
          rows.append(entry.card);
        }
        cards.get(row.id).update(row);
      }
      if (!cards.size) rows.append(el("p", "No pull requests watched."));
      const linked = Array.isArray(data.links) ? data.links : [];
      links.replaceChildren(...linked.map(linkRow));
      if (!linked.length) links.append(el("p", "No thread PR links."));
    }
    return refresh;
  });
})(window);
