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
    const diagnostics = ["failed", "error"].includes(status) ? [
      item.exit_code != null ? "Exit code " + item.exit_code : "",
      item.stderr && "stderr\n" + item.stderr, item.output && "Output\n" + item.output,
    ].filter(Boolean) : [];
    const body = delegate ? title : summary ? label + " · " + detail : String(detail ?? "");
    return {
      id: String(item.id ?? item.message_id ?? id),
      kind,
      title: preview(title, delegate ? 240 : 80),
      preview: !delegate && body.length > 240 ? preview(body) : "",
      childThreadId: delegate && item.child_thread_id,
      detail: [body, ...diagnostics].filter(Boolean).join("\n"),
      status: ["failed", "error"].includes(status) ? "error"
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
      const content = String(m.content ?? m.text ?? "") + (m.truncated ? " [truncated]" : "");
      const wake = isT3 && wakeMarkup?.(content);
      if (!wake && (activityRoles.has(role) || (isT3 && !["assistant", "user", "delegate"].includes(role)))) {
        pending.push(event(m, role, content, "message-" + index));
        continue;
      }
      if (role !== "assistant") flush();
      const row = { ...m, role, content, wake, activityOnly: false, activity: undefined };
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
  function subagentCard(agent, status, tone, open) {
    const card = document.createElement("button");
    card.type = "button";
    card.className = "fw-chat-subagent-card";
    const led = document.createElement("span");
    led.className = "led " + tone;
    const name = document.createElement("span");
    name.textContent = agent.role || agent.title || agent.id || "Subagent";
    const tag = document.createElement("span");
    tag.className = "tag mono";
    tag.textContent = [agent.model, status].filter(Boolean).join(" · ");
    card.append(led, name, tag);
    card.addEventListener("click", open);
    return card;
  }

  root.fwThreadTranscript = { project, time, captureOpen, subagentCard, nested };
})(globalThis);
