(function initPass3OrbitAndInlineTimeline() {
  "use strict";
  if (window.__fwPass3OrbitTimelineWired) return;
  window.__fwPass3OrbitTimelineWired = true;

  const SVG_NS = "http://www.w3.org/2000/svg";
  const ICON_PATHS = Object.freeze({
    orbit: [
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "2.4" } },
      { tag: "ellipse", attrs: { cx: "12", cy: "12", rx: "9", ry: "4.1", transform: "rotate(-28 12 12)" } },
      { tag: "ellipse", attrs: { cx: "12", cy: "12", rx: "9", ry: "4.1", transform: "rotate(28 12 12)" } }
    ],
    timeline: [
      { tag: "line", attrs: { x1: "5", y1: "6", x2: "19", y2: "6" } },
      { tag: "line", attrs: { x1: "5", y1: "12", x2: "15", y2: "12" } },
      { tag: "line", attrs: { x1: "5", y1: "18", x2: "19", y2: "18" } }
    ],
    thinking: [
      { tag: "path", attrs: { d:
        "M9.5 3a3.5 3.5 0 0 0-3.2 4.9A3.2 3.2 0 0 0 5 10.5c0 1.2.7 2.3 1.7 2.8A3 3 0 0 0 9.5 18c.9 0 1.8-.3 2.5-1 .7.7 1.6 1 2.5 1a3 3 0 0 0 " +
          "2.8-4.7A3.2 3.2 0 0 0 19 10.5c0-1-.5-2-1.3-2.6A3.5 3.5 0 0 0 14.5 3c-1 0-1.9.4-2.5 1.1A3.4 3.4 0 0 0 9.5 3Z" } },
      { tag: "line", attrs: { x1: "12", y1: "5", x2: "12", y2: "16.5" } }
    ],
    terminal: [
      { tag: "polyline", attrs: { points: "4 7 9 12 4 17" } },
      { tag: "line", attrs: { x1: "12", y1: "17", x2: "20", y2: "17" } }
    ],
    read: [
      { tag: "path", attrs: { d: "M2 12s3.5-6 10-6 10 6 10 6-3.5 6-10 6-10-6-10-6Z" } },
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "2.6" } }
    ],
    edit: [
      { tag: "path", attrs: { d: "M12 20h9" } },
      { tag: "path", attrs: { d: "M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4 12.5-12.5Z" } }
    ],
    rag: [
      { tag: "ellipse", attrs: { cx: "12", cy: "6", rx: "7", ry: "2.8" } },
      { tag: "path", attrs: { d: "M5 6v6c0 1.5 3.1 2.8 7 2.8s7-1.3 7-2.8V6" } },
      { tag: "path", attrs: { d: "M5 12v6c0 1.5 3.1 2.8 7 2.8s7-1.3 7-2.8v-6" } }
    ],
    delegate: [
      { tag: "circle", attrs: { cx: "6", cy: "6", r: "2.4" } },
      { tag: "circle", attrs: { cx: "18", cy: "18", r: "2.4" } },
      { tag: "circle", attrs: { cx: "6", cy: "18", r: "2.4" } },
      { tag: "path", attrs: { d: "M6 8.4v7.2M8.4 6H14a4 4 0 0 1 4 4v5.6" } }
    ],
    check: [
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "9" } },
      { tag: "polyline", attrs: { points: "8.5 12.3 10.8 14.6 15.8 9.5" } }
    ],
    clock: [
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "9" } },
      { tag: "polyline", attrs: { points: "12 7 12 12 15.5 14" } }
    ],
    chevronDown: [
      { tag: "polyline", attrs: { points: "6 9 12 15 18 9" } }
    ],
    chevronRight: [
      { tag: "polyline", attrs: { points: "9 6 15 12 9 18" } }
    ],
    alert: [
      { tag: "circle", attrs: { cx: "12", cy: "12", r: "9" } },
      { tag: "line", attrs: { x1: "12", y1: "8", x2: "12", y2: "12.5" } },
      { tag: "line", attrs: { x1: "12", y1: "16", x2: "12.01", y2: "16" } }
    ]
  });

  function makeSvg(name) {
    const svg = document.createElementNS(SVG_NS, "svg");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("aria-hidden", "true");
    svg.setAttribute("focusable", "false");
    const specs = ICON_PATHS[name] || ICON_PATHS.terminal;
    for (let i = 0; i < specs.length; i += 1) {
      const s = specs[i];
      const el = document.createElementNS(SVG_NS, s.tag);
      const keys = Object.keys(s.attrs);
      for (let k = 0; k < keys.length; k += 1) {
        el.setAttribute(keys[k], s.attrs[keys[k]]);
      }
      svg.appendChild(el);
    }
    return svg;
  }

  function readAppMode() {
    const raw = (document.documentElement && document.documentElement.getAttribute("data-mode")) || "default";
    const v = String(raw).trim().toLowerCase();
    if (v === "engineer" || v === "complex" || v === "pro") return v;
    if (v === "simple" || v === "vibe" || v === "vibe_coders") return "vibe";
    return "default";
  }

  function isOrbitDefaultMode() {
    const m = readAppMode();
    return m === "default" || m === "vibe";
  }

  function formatDurationShort(ms) {
    const secs = Math.max(0, Math.floor((ms || 0) / 1000));
    if (secs < 60) return secs + "s";
    return Math.floor(secs / 60) + "m " + (secs % 60) + "s";
  }

  function summarizeOneLine(text, maxLen) {
    const clean = String(text || "").replace(/\s+/g, " ").trim();
    if (!clean) return "";
    const limit = maxLen || 84;
    return clean.length > limit ? (clean.slice(0, limit - 3).trimEnd() + "...") : clean;
  }

  function delegateTitle(rec, id) {
    for (const text of [rec.title, rec.label, rec.task_title, rec.prompt_preview, rec.role]) {
      const clean = String(text || "").trim();
      if (clean && clean !== id && !/^(?:Delegated task ["']?)?(?:t3)?del_\S+/i.test(clean)) {
        return summarizeOneLine(clean, 60);
      }
    }
    return window.__fwCompactThreadLabel?.("", id, "subagent") || summarizeOneLine(id || "Subagent", 18);
  }

  function classifyToolRow(ev) {
    const kind = String((ev && ev.kind) || "status").toLowerCase();
    const rawTitle = String((ev && (ev.title || ev.tool || ev.name)) || "").trim();
    const delegated = rawTitle.match(/^Delegated task ["']?((?:t3)?del_[\w-]+)/i);
    if (delegated) return { category: "tool", icon: "delegate", label: delegateTitle(ev.raw || ev, delegated[1]) };
    const detail = String((ev && ev.detail) || "").trim();
    const blob = (rawTitle + " " + detail).toLowerCase();

    if (kind === "thinking" || kind === "reasoning") {
      return {
        category: "thinking",
        icon: "thinking",
        label: summarizeOneLine(rawTitle && !/^thinking$/i.test(rawTitle) ? rawTitle : (detail || "Reasoning"), 82)
      };
    }
    if (/\b(rag|bm25|retriev|vector|docs\.sqlite3|symbols\.sqlite3|querying rag)\b/i.test(blob)) {
      const label = /^querying\s+rag/i.test(rawTitle)
        ? rawTitle
        : ("Querying RAG" + (rawTitle && !/^(rag|rag_search|rag_inject)$/i.test(rawTitle) ? (": " + summarizeOneLine(rawTitle, 52)) : ""));
      return { category: "tool", icon: "rag", label: label };
    }
    if (/^\s*(read|reading|view|open|cat|get_file|read_file|inspect)\b/i.test(rawTitle)) {
      const cleaned = rawTitle.replace(/^(read_file|get_file|read|view|open|cat)\s*:?\s*/i, "").trim();
      const label = /^reading\b/i.test(rawTitle) ? rawTitle : ("Reading " + (cleaned || "file"));
      return { category: "tool", icon: "read", label: summarizeOneLine(label, 76) };
    }
    if (/^\s*(edit|editing|write|writing|patch|replace|create_file|edit_file|write_file)\b/i.test(rawTitle)) {
      const cleaned = rawTitle.replace(/^(edit_file|write_file|create_file|edit|write|patch)\s*:?\s*/i, "").trim();
      const label = /^editing\b/i.test(rawTitle) ? rawTitle : ("Editing " + (cleaned || "file"));
      return { category: "tool", icon: "edit", label: summarizeOneLine(label, 76) };
    }
    if (kind === "tool_call" || kind === "tool_result" || /^\s*(run|running|exec|shell|bash|powershell|git|pytest|cargo|npm|node)\b/i.test(rawTitle)) {
      const cleaned = rawTitle.replace(/^(run_command|exec|shell)\s*:?\s*/i, "").trim();
      const label = /^running\b/i.test(cleaned) ? cleaned : ("Running " + (cleaned || "tool"));
      return { category: "tool", icon: "terminal", label: summarizeOneLine(label, 76) };
    }
    return {
      category: "status",
      icon: kind === "error" ? "alert" : (kind === "done" ? "check" : "terminal"),
      label: summarizeOneLine(rawTitle || kind, 76)
    };
  }

  /* ── Real-Data PromptTraceStore (Zero Fabricated Telemetry) ──────────── */

  const subscribers = new Set();
  const traceState = {
    current: null,
    subagents: [],
    adhoc: [],
    gateQueue: null,
    rag: null
  };

  // Keep only what this store actually publishes from the host snapshot.
  function syncTraceLiveFields(data) {
    traceState.gateQueue = data.gate_queue;
    traceState.rag = data.prompt_trace?.rag;
  }

  function buildCompositeSnapshot() {
    const base = traceState.current ? Object.assign({}, traceState.current) : {};
    base.subagents = traceState.subagents.slice();
    base.adhoc = traceState.adhoc.slice();
    if (traceState.gateQueue) base.gate_queue = traceState.gateQueue;
    if (!base.rag && traceState.rag) base.rag = traceState.rag;
    return base;
  }

  function notifyTraceSubscribers() {
    if (!subscribers.size) return;
    const snap = buildCompositeSnapshot();
    subscribers.forEach((fn) => {
      try { fn(snap); } catch (_) {}
    });
  }

  function openTraceTool(row) {
    return /^(running|active)$/i.test(row.status) && (row.kind === "tool_call" ||
      (row.kind === "status" && /^Running\s*\u00b7/i.test(row.title)));
  }

  // Match the producer's command before the UI shortens its title to "Command".
  // Codex sends the first line plus an optional exit suffix. Detail may be output.
  function traceToolFrame(owner, rows, ev, kind, id, result, mirroredKey) {
    const title = String(ev.title || "").trim();
    const start = kind === "status" && title.match(/^(?:Fallback to (.+)|Retrying via loopback|Dispatching to (.+)|Running (.+) CLI\b|Session\s*\u00b7)/i);
    const provider = ev.execution?.provider || ev.provider || start?.[1] || start?.[2] || start?.[3];
    const reset = !!(start || (provider && owner.traceProvider && provider !== owner.traceProvider));
    if (reset || provider) owner.traceProvider = provider;
    if (!result && kind !== "tool_call") return { reset };

    const label = ev.command ? ">_ " + ev.command :
      result && title.startsWith(">_ ") ? title.replace(/ \(exit -?\d+\)$/, "") : title;
    const generic = !label || /^(tool(?: result| error)?|tool_result|command result)$/i.test(label);
    const commandTool = /^(run_command|bash|shell|execute)$/i.test(label);
    const candidates = reset || (!result && !id) ? [] : rows.filter(row => {
      if (!openTraceTool(row)) return false;
      if (id) return row.id === id;
      const name = row.toolLabel || row.title || "";
      return generic || name === label || (commandTool && name.startsWith(">_ ")) ||
        (label.startsWith(">_ ") && name.startsWith(">_ ") && row.detail === label.slice(3));
    });
    // The 120-row store may have evicted one of two identical calls. Replay the
    // full turn's decision using a local row key, never as a provider call ID.
    const match = mirroredKey ? candidates.find(row => row.toolKey === mirroredKey)
      : candidates.length === 1 ? candidates[0] : null;
    const toolKey = mirroredKey || match?.toolKey || (owner.nextToolKey || 0) + 1;
    owner.nextToolKey = Math.max(owner.nextToolKey || 0, toolKey);
    return { reset, toolKey, toolLabel: label,
      match, ambiguous: result && !match && candidates.length ? new Set(candidates) : null };
  }

