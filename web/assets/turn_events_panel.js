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
  mount("turnEventsPanel", async (content, run) => {
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    const form = el("form"), label = el("label", "Thread ID (blank for all threads)");
    const thread = el("input", null, "tool-select");
    thread.name = "thread_id";
    thread.maxLength = 128;
    label.append(thread);
    form.append(label, el("button", "Apply filter", "tool-btn"));
    const summary = el("p"), rows = el("ol");
    let cursor = 0, scope = "";
    async function page() {
      const query = new URLSearchParams({after_seq: String(cursor), limit: String(PAGE_EVENTS)});
      if (scope) query.set("thread_id", scope);
      const data = await request(V1_ROUTES.getTurnsEvents + "?" + query);
      if (!Array.isArray(data.events) || !Number.isSafeInteger(data.next_after_seq) || data.next_after_seq < cursor) {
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
    const next = button("Load next " + PAGE_EVENTS, () => run(page));
    next.disabled = true;
    form.addEventListener("submit", event => {
      event.preventDefault();
      run(() => {
        scope = thread.value.trim();
        cursor = 0;
        rows.replaceChildren();
        return page();
      });
    });
    content.append(form, summary, rows, next);
    return page;
  });
})(window);
