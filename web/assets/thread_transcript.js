// Shared by the embedded client and Desktop's stream selector. Keep the
// transcript separate from the original messages used for sending and polling.
(function (root) {
  "use strict";
  const activityRoles = new Set(["tool", "tool_call", "tool_result", "reasoning", "thinking",
    "command_execution", "dynamic_tool", "file_change", "file_search", "web_search", "turn_status", "status"]);
  const labels = new Map([
    ["reasoning", "Thinking"], ["thinking", "Thinking"], ["command_execution", "Command"],
    ["dynamic_tool", "Tool call"], ["file_change", "File change"], ["file_search", "File search"],
    ["web_search", "Web search"], ["tool_result", "Tool result"], ["turn_status", "Turn status"],
    ["system", "System"], ["status", "Status"],
  ]);

  function time(value) {
    if (value == null || value === "") return NaN;
    const n = typeof value === "number" || /^\d+$/.test(value) ? Number(value) : NaN;
    return Number.isFinite(n) ? new Date(n < 1e11 ? n * 1000 : n).getTime() : Date.parse(value);
  }

  function preview(value, limit = 240) {
    const text = value.trim().replace(/\s+/gu, " ");
    if (text.length <= limit) return text;
    const boundary = text.lastIndexOf(" ", limit);
    return (boundary < 0 ? "" : text.slice(0, boundary)) + "…";
  }

  // Keep siblings ordered, including orphans across pages and cyclic input.
  function nested(items) {
    const ids = new Set(items.map(item => item.thread_id || item.id));
    const children = new Map(), result = [], seen = new Set();
    for (const item of items) {
      if (!children.has(item.parent_thread_id)) children.set(item.parent_thread_id, []);
      children.get(item.parent_thread_id).push(item);
    }
    function visit(root) {
      const stack = [root];
      while (stack.length) {
        const item = stack.pop();
        if (seen.has(item)) continue;
        seen.add(item);
        result.push(item);
        const kids = children.get(item.thread_id || item.id) || [];
        for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
      }
    }
    for (const item of items) if (!ids.has(item.parent_thread_id)) visit(item);
    items.forEach(visit);
    return result;
  }

  function traceDetail(body, item, type, status, failed) {
    const completed = status === "completed";
    if (!failed && !completed && status !== "interrupted" && status !== "cancelled") return body;
    // Keep existing failure diagnostics. Only completed commands expose new output.
    const diagnostics = failed || (completed && type === "command_execution");
    const timing = Number.isSafeInteger(item.elapsed_ms) && item.elapsed_ms >= 0
      ? "Elapsed " + item.elapsed_ms + " ms" : "";
    const exit = diagnostics && Number.isSafeInteger(item.exit_code) ? "Exit code " + item.exit_code : "";
    const stderr = failed && typeof item.stderr === "string" && item.stderr;
    const output = diagnostics && typeof item.output === "string" && item.output;
    if (!timing && !exit && !stderr && !output) return body;
    const metadata = timing && exit ? timing + " · " + exit : timing || exit;
    return [body, metadata, stderr && "stderr", stderr, output && "Output", output].filter(Boolean).join("\n");
  }

  function event(item, type, detail, id) {
    const value = String(item.status || "").toLowerCase();
    const status = /^[a-z_]{1,32}$/.test(value) ? value : "unknown";
    const kind = type === "reasoning" || type === "thinking" ? "thinking"
      : ["system", "status", "turn_status"].includes(type) ? "status"
      : type === "tool_result" ? "tool_result" : "tool_call";
    const label = labels.get(type) || type.replaceAll("_", " ");
    const summary = ["dynamic_tool", "file_change", "file_search", "web_search"].includes(type)
      ? String(detail ?? "").split("\n", 1)[0].trim() : "";
    const target = [item.provider, item.model].filter(Boolean).join(" / ");
    const delegate = type === "dynamic_tool" && (item.task_title || item.child_thread_id || target);
    const title = delegate ? [item.task_title || "Delegate", target].filter(Boolean).join(" · ")
      : String(item.toolName || item.name || summary || label);
    const failed = status === "failed" || status === "error";
    const body = delegate ? title : summary ? label + " · " + detail : String(detail ?? "");
    return {
      id: String(item.id ?? item.message_id ?? id),
      kind,
      title: preview(title, delegate ? 240 : 80),
      preview: !delegate && body.length > 240 ? preview(body) : "",
      childThreadId: delegate && item.child_thread_id,
      detail: traceDetail(body, item, type, status, failed),
      status: failed ? "error"
        : ["running", "working", "in_progress", "streaming"].includes(status) ? "running"
        : status === "completed" ? "done" : status,
    };
  }

  function project(messages, traces, isT3, wakeMarkup) {
    const rows = [];
    let pending = [];
    const flush = () => {
      if (pending.length) rows.push({ role: "system", content: "", activity: pending, activityOnly: true });
      pending = [];
    };
    // The bridge returns two independently paged lists and no turn IDs.
    // Interleave by timestamp, never carrying activity across a user boundary.
    const timed = [], undated = [];
    for (const [index, tr] of (Array.isArray(traces) ? traces : []).entries()) {
      if (!tr || typeof tr !== "object") continue;
      const at = time(tr.updated_at ?? tr.created_at);
      const entry = event(tr, String(tr.type || tr.kind || "tool"), tr.summary ?? tr.detail ?? tr.text, "trace-" + index);
      if (Number.isFinite(at)) timed.push({ at, entry });
      else undated.push(entry);
    }
    timed.sort((a, b) => a.at - b.at);
    let next = 0;
    for (const [index, m] of messages.entries()) {
      if (!m || typeof m !== "object") continue;
      const role = String(m.role || "assistant").toLowerCase();
      const at = time(m.created_at ?? m.timestamp);
      while (next < timed.length && (timed[next].at < at || (role !== "user" && timed[next].at === at))) {
        pending.push(timed[next++].entry);
      }
      const text = String(m.content ?? m.text ?? "");
      const marked = text + (m.truncated ? " [truncated]" : "");
      const wake = isT3 && wakeMarkup?.(marked);
      if (!wake && (activityRoles.has(role) || (isT3 && !["assistant", "user", "delegate"].includes(role)))) {
        pending.push(event(m, role, marked, "message-" + index));
        continue;
      }
      if (role !== "assistant") flush();
      // A cut T3 message with an ID gets an expand control instead of a text marker.
      const expandable = Boolean(isT3 && m.truncated && (m.message_id ?? m.id) != null && m.message_id !== "");
      const row = { ...m, role, content: expandable ? text : marked, wake, expandable,
        activityOnly: false, activity: undefined };
      if (pending.length) row.activity = pending;
      pending = [];
      rows.push(row);
    }
    pending.push(...timed.slice(next).map(item => item.entry));
    flush();
    // No timestamp means there is no basis for attributing a trace to a reply.
    if (undated.length) rows.push({ role: "system", content: "", activity: undated, activityOnly: true });
    return rows;
  }
  // The bridge polls full snapshots. Preserve expanded steps even when a
  // previously standalone trace is moved under its newly arrived answer.
  // Keep unchanged transcript rows mounted. In particular, a poll that changes
  // the tail should not restart image fetches, decoding or an open preview.
  const rowVersions = new WeakMap();
  function reconcile(stream, tid, tray) {
    const mounted = typeof stream.insertBefore === "function";
    const previous = new Map();
    if (mounted) {
      for (let row = stream.firstChild; row; row = row.nextSibling) {
        const key = row.dataset?.replyId;
        if (key && row.dataset.replyThread === String(tid) && rowVersions.has(row)) previous.set(key, row);
      }
    } else {
      stream.replaceChildren();
    }
    root.fwSubthreadsTray?.mount(stream, tray);
    const ordered = new Set();
    function place(row) {
      if (mounted) ordered.add(row);
      else stream.appendChild(row);
    }
    function retain(message, version) {
      if (!version) return false;
      const key = String(message.id ?? message.message_id ?? "");
      const row = previous.get(key);
      previous.delete(key);
      if (!row || rowVersions.get(row) !== version || row.dataset.mediaFailed) return false;
      place(row);
      return true;
    }
    return {
      retain,
      add(row, version) {
        if (version) rowVersions.set(row, version);
        place(row);
      },
      finish() {
        if (!mounted) return;
        // Prune first so one obsolete row doesn't move the entire retained tail.
        const first = () => tray?.parentNode === stream ? tray.nextSibling : stream.firstChild;
        let cursor = first();
        while (cursor) {
          const old = cursor;
          cursor = old.nextSibling;
          if (!ordered.has(old)) old.remove();
        }
        cursor = first();
        const active = stream.ownerDocument?.activeElement;
        for (const row of ordered) {
          // insertBefore blurs a moved subtree. Leave the focused row in place
          // and move any skipped siblings past it when their turn comes.
          if (row === cursor || (active && row.parentNode === stream && row.contains(active))) cursor = row.nextSibling;
          else stream.insertBefore(row, cursor);
        }
        root.fwThreadMedia?.remount?.(stream);
      }
    };
  }

  // Rows mounted outside a reconcile pass stay retainable.
  function remember(row, version) {
    if (version) rowVersions.set(row, version);
  }

  function captureOpen(stream) {
    const opened = new Set();
    const key = el => {
      const row = el.closest(".orch-entry");
      const step = el.dataset.traceId ?? el.querySelector("[data-trace-id]")?.dataset.traceId;
      return JSON.stringify([row?.dataset.replyThread, el.className.split(" ")[0],
        step ?? (row?.dataset.replyId || row?.dataset.rawMessage)]);
    };
    for (const el of stream.querySelectorAll("details[open]")) opened.add(key(el));
    return () => {
      if (opened.size) {
        for (const el of stream.querySelectorAll("details")) if (opened.has(key(el))) el.open = true;
      }
    };
  }
  function expandControl(message, expand) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = "fw-chat-expand-message";
    const total = Number(message.total_chars);
    button.textContent = "Expand full message" +
      (Number.isFinite(total) && total > 0 ? " (" + total.toLocaleString("en-US") + " characters)" : "");
    button.addEventListener("click", () => expand(message, button));
    return button;
  }

  const SECOND_MS = 1000, MINUTE_MS = 60 * SECOND_MS, HOUR_MS = 60 * MINUTE_MS;
  function duration(ms) {
    if (!Number.isFinite(ms) || ms < 0) return "";
    if (ms < MINUTE_MS) return Math.floor(ms / SECOND_MS) + "s";
    if (ms < HOUR_MS) return Math.floor(ms / MINUTE_MS) + "m " + Math.floor(ms % MINUTE_MS / SECOND_MS) + "s";
    return Math.floor(ms / HOUR_MS) + "h " + Math.floor(ms % HOUR_MS / MINUTE_MS) + "m";
  }
  // A running agent counts up to now. A finished one stops at its completion time.
  // A missing start or end reads "elapsed unknown", never 0s.
  function elapsed(agent, active, now = Date.now()) {
    const start = time(agent.started_at ?? agent.created_at);
    const end = active ? now : [agent.completed_at, agent.updated_at].map(time).find(Number.isFinite);
    return duration(end - start) || "elapsed unknown";
  }
  // Delegated work stays a one-line pill until opened. The choice survives re-renders.
  const openPills = new Set();
  const DETAIL_LIMIT = 4000;
  function pillBody(body, agent, open) {
    const meta = [agent.provider, agent.reasoning_effort || agent.effort].filter(Boolean).join(" · ");
    const parts = [["", meta], ["Task", agent.task || agent.prompt],
      ["Output", agent.output || agent.summary || agent.result || agent.reply || agent.text || agent.snippet],
      ["Error", agent.error]];
    for (const [label, value] of parts) {
      if (typeof value !== "string" || !value.trim()) continue;
      const block = document.createElement("div");
      block.className = "fw-chat-subagent-detail";
      block.textContent = (label ? label + ": " : "") +
        (value.length > DETAIL_LIMIT ? value.slice(0, DETAIL_LIMIT) + "…" : value);
      body.appendChild(block);
    }
    const link = document.createElement("button");
    link.type = "button";
    link.className = "mini-btn fw-chat-subagent-open";
    link.textContent = "Open thread →";
    link.addEventListener("click", open);
    body.appendChild(link);
  }
  function subagentCard(agent, status, tone, open, active = false, now = Date.now()) {
    const card = document.createElement("div");
    card.className = "fw-chat-subagent-card";
    const id = String(agent.id ?? agent.subagent_id ?? agent.run_id ?? agent.child_thread_id ?? "");
    card.dataset.subagentId = id;
    const head = document.createElement("button");
    head.type = "button";
    head.className = "fw-chat-subagent-head";
    const led = document.createElement("span");
    led.className = "led " + tone + (active ? " is-spinning" : "");
    const name = document.createElement("span");
    name.className = "fw-chat-subagent-title";
    name.textContent = agent.role || agent.title || agent.id || "Subagent";
    const badge = document.createElement("span");
    badge.className = "fw-chat-subagent-status is-" + tone;
    badge.textContent = status || "Unknown";
    const tag = document.createElement("span");
    tag.className = "tag mono";
    const model = document.createElement("span");
    model.textContent = agent.model ? agent.model + " · " : "";
    const clock = document.createElement("span");
    clock.className = "fw-chat-subagent-elapsed";
    clock.textContent = elapsed(agent, active, now);
    const start = time(agent.started_at ?? agent.created_at);
    if (active && Number.isFinite(start)) clock.dataset.startedMs = String(start);
    tag.append(model, clock);
    const chevron = document.createElement("span");
    chevron.className = "fw-chat-subagent-chevron";
    chevron.setAttribute?.("aria-hidden", "true");
    chevron.textContent = "›";
    head.append(led, name, badge, tag, chevron);
    const body = document.createElement("div");
    body.className = "fw-chat-subagent-body";
    const show = expanded => {
      head.setAttribute?.("aria-expanded", String(expanded));
      body.hidden = !expanded;
      if (expanded && !body.firstChild) pillBody(body, agent, open);
    };
    head.addEventListener("click", () => {
      const expanded = body.hidden;
      if (id && expanded) openPills.add(id);
      else openPills.delete(id);
      show(expanded);
    });
    show(openPills.has(id));
    card.append(head, body);
    return card;
  }
  // Advance the clocks of running cards between transcript refreshes.
  function tickElapsed(stream, now = Date.now()) {
    for (const clock of stream?.querySelectorAll?.(".fw-chat-subagent-elapsed[data-started-ms]") ?? []) {
      clock.textContent = duration(now - Number(clock.dataset.startedMs)) || "elapsed unknown";
    }
  }
  // Insert or replace one card in place, keeping scroll and the other rows.
  function upsertSubagentCard(stream, card) {
    const id = card.dataset.subagentId;
    const old = id && [...stream.querySelectorAll(".fw-chat-subagent-card")]
      .find(el => el.dataset.subagentId === id);
    if (old) old.replaceWith(card);
    else stream.appendChild(card);
    return !old;
  }

  // Drops the inline card for a subagent id; returns true when one was removed.
  function removeSubagentCard(stream, id) {
    const key = String(id ?? "");
    const old = key && [...stream.querySelectorAll(".fw-chat-subagent-card")]
      .find(el => el.dataset.subagentId === key);
    if (old) old.remove();
    return !!old;
  }

  root.fwThreadTranscript = { project, time, remember, reconcile, captureOpen, subagentCard, nested, expandControl, elapsed,
    tickElapsed, upsertSubagentCard, removeSubagentCard };
})(globalThis);
