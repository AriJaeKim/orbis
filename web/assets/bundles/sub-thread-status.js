
function classifySubStatus(item) {
  const label = String(item?.status || item?.state || "").trim().toLowerCase() || "unknown";
  switch (label.replace(/[ -]/g, "_")) {
    case "running": case "working": case "starting": case "active": case "streaming": case "in_progress":
      return { bucket: "in_progress", label, tone: "accent" };
    case "queued": case "waiting": case "pending": case "todo": case "to_do": case "idle":
      return { bucket: "waiting", label, tone: "amber" };
    case "blocked": case "failed": case "error": case "errored":
      return { bucket: "done", label, tone: "danger" };
    case "cancelled": case "canceled":
      return { bucket: "done", label, tone: "muted" };
    case "no_change": case "continued": case "done": case "completed": case "finished": case "succeeded": case "success":
      return { bucket: "done", label, tone: "ok" };
    default:
      return { bucket: "unknown", label, tone: "muted" };
  }
}

function subStatusLabel(item) {
  const { label, bucket } = classifySubStatus(item);
  if (bucket === "in_progress") return "Running";
  if (label === "canceled") return "Cancelled";
  return label.replace(/_/g, " ").replace(/\b\w/g, c => c.toUpperCase());
}

// Aliases bridge live child thread IDs and the IDs in persisted delegate records.
function bareSubagentId(id) {
  return String(id || "").trim().replace(/^delegate:/, "").replace(/^t3:/, "");
}

function mergeSubagents(items) {
  const aliases = new Map(), rows = new Set();
  const time = item => {
    if (Number.isFinite(item.updated_at_ms)) return item.updated_at_ms;
    const t = item.updated_at || item.finished_at || item.completed_at || item.started_at || item.created_at;
    return typeof t === "number" ? (t < 1e12 ? t * 1000 : t) : Date.parse(t);
  };
  for (const item of items) {
    if (!item || typeof item !== "object") continue;
    const ids = [item.child_thread_id, item.child_thread_id ? null : item.thread_id, item.delegate_id, item.subagent_id, item.id]
      .map(bareSubagentId).filter(Boolean);
    if (!ids.length) continue;
    const matches = new Set(ids.map(id => aliases.get(id)).filter(Boolean));
    let row = Object.fromEntries(Object.entries(item).filter(([, value]) =>
      value != null && (typeof value !== "string" || value.trim())));
    if (!Number.isFinite(row.updated_at_ms)) delete row.updated_at_ms;
    if (!row.status && row.state) row.status = row.state;
    const keys = new Set(ids);
    for (const match of matches) {
      rows.delete(match);
      for (const id of match.keys) keys.add(id);
      const old = match.row, delta = time(row) - time(old);
      const rank = r => ({ unknown: 0, done: 1, waiting: 2, in_progress: 3 })[classifySubStatus(r).bucket];
      const keep = Number.isFinite(delta) && delta !== 0 ? delta < 0 : rank(old) > rank(row);
      const [winner, other] = keep ? [old, row] : [row, old];
      row = { ...other, ...winner };
      if (String(other.thread_id).startsWith("t3:") && !String(winner.thread_id).startsWith("t3:"))
        row.thread_id = other.thread_id;
      const updated = time(winner);
      if (Number.isFinite(updated)) row.updated_at_ms = updated;
    }
    const entry = { row, keys };
    for (const id of keys) aliases.set(id, entry);
    rows.add(entry);
  }
  return Array.from(rows, entry => entry.row);
}

function subThreadToggle(items, content, key) {
  const counts = { in_progress: 0, waiting: 0, done: 0, unknown: 0 };
  for (const item of items) counts[classifySubStatus(item).bucket]++;
  const button = document.createElement("button");
  button.type = "button";
  button.className = "fw-subagents-toggle";
  const summary = document.createElement("span");
  summary.textContent = "Sub-Threads · " + counts.in_progress + " in progress · " + counts.waiting + " to do"
    + " · " + counts.done + " done" + (counts.unknown ? " · " + counts.unknown + " unknown" : "") + " · " + items.length + " total";
  button.appendChild(summary);
  bindSubThreadToggle(button, content, key);
  return button;
}

function bindSubThreadToggle(button, content, key) {
  const arrow = document.createElement("span");
  arrow.className = "fw-subagents-chevron";
  arrow.setAttribute("aria-hidden", "true");
  button.appendChild(arrow);
  function update(collapsed) {
    button.setAttribute("aria-expanded", String(!collapsed));
    content.hidden = collapsed;
    content.closest(".fw-subagents-card")?.classList.toggle("is-minimized", collapsed);
    arrow.textContent = collapsed ? "▸" : "▾";
  }
  let initial = false;
  try { initial = localStorage.getItem(key) === "1"; } catch (_) {}
  update(initial);
  button.addEventListener("click", () => {
    update(!content.hidden);
    try { localStorage.setItem(key, content.hidden ? "1" : "0"); } catch (_) {}
    window.__fwSyncScrollBottomBtn?.();
  });
}

const SUBS_COLLAPSED_KEY_PREFIX = "fw_subthreads_category_collapsed_v1_";
const SUBS_PREVIEW_CHARS = 280;

function delegatePreview(value, skipTelemetry = false) {
  const text = String(value || "").trim();
  if (text.startsWith("{")) {
    try {
      const data = JSON.parse(text);
      const obj = data && typeof data.result === "object" && data.result !== null ? data.result : data;
      if (typeof data.result === "string" && data.result.trim()) return data.result.trim();
      if (obj && typeof obj.response === "string") {
        if (obj.response.trim()) return obj.response.trim();
        if ("status" in obj || "usage" in obj || "conversation_id" in obj) {
          return skipTelemetry ? "" : "Empty response";
        }
      }
      if (skipTelemetry && ("duration_api_ms" in data || "stop_reason" in data)) return "";
    } catch (_) {
      if (skipTelemetry && /^\{\s*"(duration_api_ms|stop_reason)"\s*:/.test(text)) return "";
    }
  }
  return text;
}

function subsCardPreview(item) {
  for (const value of [item.summary, item.result, item.output, item.text, item.snippet, item.error, item.prompt, item.task]) {
    const preview = delegatePreview(value, true);
    if (preview) return preview.slice(0, SUBS_PREVIEW_CHARS);
  }
  return "(open thread for full conversation)";
}
