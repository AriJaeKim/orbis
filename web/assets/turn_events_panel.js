/* Durable turn lifecycle events, read forward from a sequence cursor. */
(function (host) {
  "use strict";
  const {mount, el, button, request} = host.FWOperatorPanel;
  const PAGE_EVENTS = 100;
  const MAX_ROWS = 300;
  function detail(payload) {
    if (!payload) return [];
    const parts = [payload.error, payload.reason, payload.provider].filter(Boolean);
    // A missing reading stays unknown. It is never shown as zero.
    if (payload.reason) parts.push(payload.quota_pct == null ? "quota unknown" : "quota " + payload.quota_pct + "%");
    if (payload.consecutive_restarts != null) parts.push("restart " + payload.consecutive_restarts);
    return parts;
  }
  function line(event) {
    return [event.seq, event.created_at, event.kind, event.thread_id || "no thread", event.prompt_id,
      ...detail(event.payload)].filter(part => part != null && part !== "").join(" · ");
  }
  const SETTLEMENT_LABELS = {
    settled: "Settled",
    waiting_for_dependencies: "Waiting for dependencies",
    waiting_for_input: "Waiting for input",
  };
  function settlementLine(data) {
    const label = SETTLEMENT_LABELS[data.state];
    if (!label || !Array.isArray(data.dependencies) || !Array.isArray(data.waiting_runtime_requests)) {
      throw new Error("Invalid settlement");
    }
    const open = data.dependencies.filter(dep => dep.status === "pending" || dep.status === "delivered");
    const openCount = data.truncated ? open.length + "+" : String(open.length);
    const parts = [label, openCount + " open dependencies", data.waiting_runtime_requests.length + " waiting requests"];
    if (data.truncated) parts.push("list truncated");
    return parts.join(" · ");
  }
  mount("turnEventsPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const form = el("form"), label = el("label", "Thread ID (blank for all threads)");
    const thread = el("input", null, "tool-select");
    thread.name = "thread_id";
    thread.maxLength = 128;
    label.append(thread);
    form.append(label, el("button", "Apply filter", "tool-btn"));
    const summary = el("p"), settlement = el("p"), rows = el("ol");
    let cursor = 0, scope = "";
    async function page() {
      // The daemon reads literal ASCII IDs, including colons in MCP thread IDs.
      const query = "after_seq=" + cursor + "&limit=" + PAGE_EVENTS + (scope ? "&thread_id=" + scope : "");
      const data = await request(V1_ROUTES.getTurnsEvents + "?" + query);
      if (!Array.isArray(data.events) || !Number.isSafeInteger(data.next_after_seq) || data.next_after_seq < cursor
          || (data.has_more === true && data.next_after_seq === cursor)) {
        throw new Error("Invalid turn event page");
      }
      for (const event of data.events) rows.append(el("li", line(event)));
      while (rows.children.length > MAX_ROWS) rows.children[0].remove();
      cursor = data.next_after_seq;
      next.disabled = data.has_more !== true;
      summary.textContent = cursor === 0 ? "No turn events recorded." :
        "Read through sequence " + cursor + (next.disabled ? ". No newer events." : ". More events are stored.");
      return data.events.length + " events loaded";
    }
    async function settle() {
      settlement.textContent = "";
      if (!scope) return;
      const query = "thread_id=" + scope;
      settlement.textContent = "Settlement: " + settlementLine(await request(V1_ROUTES.getTurnsSettlement + "?" + query));
    }
    const next = button("Load next " + PAGE_EVENTS, () => run(page));
    next.disabled = true;
    form.addEventListener("submit", event => {
      event.preventDefault();
      run(() => {
        const id = thread.value.trim();
        if (!/^[A-Za-z0-9_.:-]{0,128}$/.test(id)) throw new Error("Invalid thread ID");
        scope = id;
        cursor = 0;
        rows.replaceChildren();
        return settle().then(page);
      });
    });
    content.append(form, settlement, summary, rows, next);
    return () => settle().then(page);
  });
})(window);
