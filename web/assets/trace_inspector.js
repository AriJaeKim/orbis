(function (host) {
  "use strict";
  // Snapshot in ring order (oldest first). IDs must be strings to preserve all 128 bits.
  // { retention: { capacity, retained_count, oldest, newest }, records: [...] }
  // Grouped traces with { trace_id, spans } are also accepted.
  const hops = ["cli", "hooks", "mcp", "http", "peer", "delegate"];
  const limit = 50;
  function field(value) {
    return typeof value === "string" && value.trim() ? value : null;
  }
  function count(value) {
    return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
  }
  function object(value) {
    return value && typeof value === "object" && !Array.isArray(value) ? value : {};
  }
  function parseSnapshot(input) {
    const data = object(input);
    const retention = object(data.retention);
    const capacity = count(retention.capacity);
    const retained = count(retention.retained_count);
    const oldest = field(retention.oldest);
    const newest = field(retention.newest);
    const summary = `Ring: ${retained ?? "unknown"} retained / ${capacity ?? "unknown"} capacity`;
    const windowText = `Oldest: ${oldest ?? "unknown"} · Newest: ${newest ?? "unknown"}`;
    const rows = data.records ?? data.traces;
    const traces = new Map();
    if (Array.isArray(rows)) {
      let remaining = 1024;
      for (const row of rows.slice(-remaining).reverse()) {
        if (!remaining) break;
        const record = object(row);
        const id = field(record.trace_id);
        if (!id || (!traces.has(id) && traces.size >= limit)) continue;
        const spans = traces.get(id) ?? new Map();
        traces.set(id, spans);
        const items = Array.isArray(record.spans) ? record.spans.slice(-remaining) : [record];
        remaining -= items.length;
        for (const item of items) {
          const span = object(item);
          const name = field(span.hop)?.toLowerCase();
          const hop = name === "hook" ? "hooks" : name === "daemon" ? "http" : name;
          if (!hop || !hops.includes(hop)) continue;
          const ms = span.duration_ms;
          const latency = typeof ms === "number" && Number.isFinite(ms) && ms >= 0 ? `${ms} ms` : "unknown";
          const error = field(span.error) ?? (span.status === "error" ? "error" : null);
          const values = spans.get(hop) ?? [];
          values.push([field(span.label), latency, error].filter(Boolean).join(" · "));
          spans.set(hop, values);
        }
      }
    }
    const empty = Array.isArray(rows) && rows.length === 0;
    return { summary, windowText, traces, empty };
  }

  // load(signal) resolves to a snapshot. Call destroy() before removing the mount.
  function mount(root, load) {
    const doc = root.ownerDocument;
    function element(tag, text) {
      const node = doc.createElement(tag);
      if (text !== undefined) node.textContent = text;
      return node;
    }
    function button(text, handler) {
      const node = element("button", text);
      node.type = "button";
      node.onclick = handler;
      return node;
    }
    const card = element("section");
    card.setAttribute("aria-label", "Trace inspector");
    card.style.overflowWrap = "anywhere";
    const body = element("div");
    const action = button("Refresh", refresh);
    card.append(element("h3", "Trace history"), action, body);
    root.append(card);
    let current;
    let destroyed = false;

    function message(text, role = "status") {
      const node = element("p", text);
      node.setAttribute("role", role);
      body.append(node);
    }

    function trace(id, spans, request) {
      const row = element("article");
      const code = element("code", id);
      code.style.userSelect = "all";
      const feedback = element("span");
      feedback.setAttribute("role", "status");
      const copy = button("Copy trace ID", async () => {
        if (request.signal.aborted) return;
        let result;
        try {
          await host.navigator.clipboard.writeText(id);
          result = "Trace ID copied.";
        } catch {
          result = "Clipboard unavailable. Select and copy the trace ID manually.";
        }
        if (!request.signal.aborted) feedback.textContent = result;
      });
      const grid = element("dl");
      grid.style.display = "grid";
      grid.style.gridTemplateColumns = "repeat(auto-fit, minmax(7rem, 1fr))";
      for (const hop of hops) {
        const cell = element("div");
        const value = element("dd", spans.get(hop)?.join(", ") ?? "unknown");
        value.style.margin = "0";
        cell.append(element("dt", hop), value);
        grid.append(cell);
      }
      row.append(code, " ", copy, feedback, grid);
      return row;
    }

    async function refresh() {
      if (destroyed) return;
      current?.abort();
      const request = current = new AbortController();
      action.textContent = "Refresh";
      body.replaceChildren();
      message("Loading traces…");
      try {
        const input = await load(request.signal);
        if (request.signal.aborted || current !== request) return;
        const { summary, windowText, traces, empty } = parseSnapshot(input);
        const retention = element("p", summary);
        retention.append(element("br"), windowText);
        body.replaceChildren(retention);
        if (!traces.size) message(empty ? "No traces retained." : "Trace history unknown.");
        else body.append(element("p", `Newest first · Up to ${limit} traces`));
        for (const [id, spans] of traces) body.append(trace(id, spans, request));
      } catch {
        if (request.signal.aborted || current !== request) return;
        body.replaceChildren();
        message("Could not load trace history.", "alert");
        action.textContent = "Retry";
      }
    }

    function destroy() {
      destroyed = true;
      current?.abort();
      card.remove();
    }
    void refresh();
    return { refresh, destroy };
  }
  host.FWTraceInspector = { mount };
  const root = document.getElementById("traceInspector");
  let panel;
  root?.addEventListener("toggle", () => {
    panel?.destroy();
    panel = root.open ? mount(root, async signal => {
      const { V1_ROUTES } = await import("./generated/v1-routes.js");
      const response = await fetch(V1_ROUTES.getTracesId.replace("{id}", "spans"), {
        signal, cache: "no-store", credentials: "same-origin", redirect: "error",
      });
      if (!response.ok) throw new Error("Trace history unavailable");
      return response.json();
    }) : undefined;
  });
})(window);
