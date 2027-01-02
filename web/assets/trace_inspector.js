(function (host) {
  "use strict";
  // Snapshot in ring order (oldest first). IDs must be strings to preserve all 128 bits.
  // { retention: { capacity, retained_count, oldest, newest }, records: [...] }
  // Grouped traces with { trace_id, spans, events, thinking } are also accepted.
  const HOPS = ["cli", "hooks", "mcp", "http", "peer", "delegate"];
  const HISTORY_TRACE_LIMIT = 50;
  const MAX_SNAPSHOT_SPANS = 1024;
  const THINKING_CLIP_CHARS = 240;
  const THINKING_WORD_FLOOR_RATIO = 0.6;
  const ARGS_PREVIEW_MAX_CHARS = 96;
  const ARG_VALUE_MAX_CHARS = 44;
  const ARG_MAX_KEYS = 4;
  const DELEGATE_PROMPT_MAX_CHARS = 88;
  const DELEGATE_FIELD_MAX_CHARS = 48;
  const STEP_TITLE_MAX_CHARS = 64;
  const MAX_STDERR_CHARS = 16384;
  const MONO_FONT = "var(--fw-font-mono, monospace)";
  const DELEGATE_OMIT_ARG_KEYS = new Set([
    "target", "role", "prompt", "task", "title", "brief",
    "provider", "providerInstanceId", "model",
  ]);
  const DELEGATE_NAME_RE = /(?:^|[._:\s-])(?:delegate_task|delegate|invoke_subagent)$/i;
  let nextControlId = 0;

  function field(value) {
    return typeof value === "string" && value.trim() ? value : null;
  }
  function count(value) {
    return typeof value === "number" && Number.isSafeInteger(value) && value >= 0 ? value : null;
  }
  function safeInt(value) {
    return typeof value === "number" && Number.isSafeInteger(value) ? value : null;
  }
  function object(value) {
    return value && typeof value === "object" && !Array.isArray(value) ? value : {};
  }
  function collapseWhitespace(text) {
    return text.trim().replace(/\s+/g, " ");
  }
  function clipCodePoints(text, maxChars) {
    const chars = Array.from(text);
    return chars.length <= maxChars ? text : `${chars.slice(0, maxChars).join("").trimEnd()}…`;
  }
  function clipWordBoundary(text, maxChars) {
    const chars = Array.from(text);
    if (chars.length <= maxChars) return { clipped: false, preview: text, full: text };
    const headChars = chars.slice(0, maxChars);
    const floor = Math.floor(maxChars * THINKING_WORD_FLOOR_RATIO);
    let cut = -1;
    for (let i = headChars.length - 1; i >= floor; i--) {
      if (/\s/.test(headChars[i])) {
        cut = i;
        break;
      }
    }
    const base = (cut > 0 ? headChars.slice(0, cut) : headChars).join("").trimEnd();
    return { clipped: true, preview: `${base}…`, full: text };
  }

  function parseExitCode(span) {
    const res = object(span.result);
    const code = safeInt(span.exit_code) ?? safeInt(span.exitCode) ??
      safeInt(res.exit_code) ?? safeInt(res.exitCode);
    return code !== null && code !== 0 ? code : null;
  }

  function parseStderr(span) {
    const res = object(span.result);
    const raw = field(span.stderr) ?? field(span.error_output) ??
      field(span.errorOutput) ?? field(res.stderr);
    if (!raw) return null;
    const trimmed = raw.replace(/^\r?\n+|\r?\n+$/g, "");
    return clipCodePoints(trimmed || raw.trim(), MAX_STDERR_CHARS);
  }

  function formatTargetValue(raw) {
    const direct = field(raw);
    if (direct) return collapseWhitespace(direct);
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    const parts = [
      field(raw.provider) ?? field(raw.providerInstanceId) ?? field(raw.driverKind),
      field(raw.model),
      field(raw.environmentId),
    ].filter(Boolean).map(collapseWhitespace);
    return parts.length ? parts.join("/") : null;
  }

  function isDelegateSpan(span, hop, toolName, spanLabel) {
    if (hop === "delegate") return true;
    if (span.delegate && typeof span.delegate === "object" && !Array.isArray(span.delegate)) return true;
    if ((toolName && DELEGATE_NAME_RE.test(toolName)) || (spanLabel && DELEGATE_NAME_RE.test(spanLabel))) {
      return true;
    }
    if (field(span.child_thread_id) ?? field(span.childThreadId) ??
        field(span.task_title) ?? field(span.taskTitle)) {
      return true;
    }
    return Boolean(field(span.role) && (
      span.target !== undefined || field(span.prompt) || field(span.task) || field(span.model)
    ));
  }

  function extractDelegatePreview(span, hop, toolName, spanLabel) {
    if (!isDelegateSpan(span, hop, toolName, spanLabel)) return null;
    const del = object(span.delegate);
    const argsObj = object(span.args ?? span.arguments ?? span.tool_args ?? span.toolArgs ?? span.input);
    const providerModel = [
      field(del.provider) ?? field(del.providerInstanceId) ?? field(span.provider) ??
        field(span.providerInstanceId) ?? field(argsObj.provider) ?? field(argsObj.providerInstanceId),
      field(del.model) ?? field(span.model) ?? field(argsObj.model),
    ].filter(Boolean).map(collapseWhitespace).join("/");
    const target = formatTargetValue(del.target) ?? formatTargetValue(span.target) ??
      formatTargetValue(argsObj.target) ?? (providerModel || null);
    const role = field(del.role) ?? field(span.role) ?? field(argsObj.role);
    const rawPrompt = field(del.prompt) ?? field(span.prompt) ?? field(del.task) ?? field(span.task) ??
      field(del.task_title) ?? field(span.task_title) ?? field(del.taskTitle) ?? field(span.taskTitle) ??
      field(del.brief) ?? field(span.brief) ?? field(argsObj.prompt) ?? field(argsObj.task) ??
      field(argsObj.title) ?? field(argsObj.brief);
    const childId = field(del.child_thread_id) ?? field(del.childThreadId) ??
      field(span.child_thread_id) ?? field(span.childThreadId);

    const parts = [];
    if (target) parts.push(`→ ${clipCodePoints(target, DELEGATE_FIELD_MAX_CHARS)}`);
    if (role) parts.push(`role: ${clipCodePoints(collapseWhitespace(role), DELEGATE_FIELD_MAX_CHARS)}`);
    if (rawPrompt) {
      parts.push(`"${clipWordBoundary(collapseWhitespace(rawPrompt), DELEGATE_PROMPT_MAX_CHARS).preview}"`);
    }
    if (childId) parts.push(`child: ${clipCodePoints(collapseWhitespace(childId), DELEGATE_FIELD_MAX_CHARS)}`);
    return parts.length ? parts.join(" · ") : null;
  }

  function formatArgValue(val) {
    if (typeof val === "string") return `"${clipCodePoints(collapseWhitespace(val), ARG_VALUE_MAX_CHARS)}"`;
    if (typeof val === "number" || typeof val === "boolean" || val === null) return String(val);
    if (Array.isArray(val)) {
      if (!val.length) return "[]";
      if (val.length <= 2 && val.every(item => typeof item !== "object" || item === null)) {
        return `[${val.map(formatArgValue).join(", ")}]`;
      }
      return `[${val.length} items]`;
    }
    if (typeof val === "object") {
      const keys = Object.keys(val);
      return keys.length ? `{${keys.slice(0, 3).join(", ")}${keys.length > 3 ? ", …" : ""}}` : "{}";
    }
    return "";
  }

  function formatStructuredArgs(raw, omitKeys) {
    if (typeof raw === "string") {
      const clean = collapseWhitespace(raw);
      if (!clean) return null;
      if (clean.startsWith("{") || clean.startsWith("[")) {
        try {
          const parsed = JSON.parse(clean);
          if (parsed && typeof parsed === "object") return formatStructuredArgs(parsed, omitKeys);
        } catch {
          // Keep non-JSON string arguments verbatim.
        }
      }
      return clipCodePoints(clean, ARGS_PREVIEW_MAX_CHARS);
    }
    if (Array.isArray(raw)) {
      if (!raw.length) return null;
      const joined = raw.slice(0, ARG_MAX_KEYS).map(formatArgValue).filter(Boolean).join(", ");
      const suffix = raw.length > ARG_MAX_KEYS ? `, +${raw.length - ARG_MAX_KEYS} more` : "";
      return joined ? clipCodePoints(`${joined}${suffix}`, ARGS_PREVIEW_MAX_CHARS) : null;
    }
    if (raw && typeof raw === "object") {
      const entries = Object.entries(raw).filter(
        ([key, val]) => val !== undefined && (!omitKeys || !omitKeys.has(key))
      );
      if (!entries.length) return null;
      const pairs = entries.slice(0, ARG_MAX_KEYS).map(([key, val]) => `${key}=${formatArgValue(val)}`);
      const suffix = entries.length > ARG_MAX_KEYS ? `, +${entries.length - ARG_MAX_KEYS} more` : "";
      return clipCodePoints(`${pairs.join(", ")}${suffix}`, ARGS_PREVIEW_MAX_CHARS);
    }
    return null;
  }

  function extractArgsPreview(span, isDelegate, isThinkingEvent, stepTitle) {
    const explicit = span.args ?? span.arguments ?? span.tool_args ?? span.toolArgs;
    const hasExplicit = explicit !== undefined && explicit !== null;
    const candidate = hasExplicit ? explicit : (!isThinkingEvent ? span.input : undefined);
    if (candidate === undefined || candidate === null) return null;
    const preview = formatStructuredArgs(candidate, isDelegate ? DELEGATE_OMIT_ARG_KEYS : null);
    if (!preview || (!hasExplicit && typeof candidate === "string" && preview === stepTitle)) return null;
    return preview;
  }

  function parseSnapshot(input) {
    const data = object(input);
    const retention = object(data.retention);
    const capacity = count(retention.capacity);
    const retained = count(retention.retained_count);
    const summary = `Ring: ${retained ?? "unknown"} retained / ${capacity ?? "unknown"} capacity`;
    const windowText = `Oldest: ${field(retention.oldest) ?? "unknown"} · Newest: ${field(retention.newest) ?? "unknown"}`;
    const rows = data.records ?? data.traces;
    const traces = new Map();
    if (Array.isArray(rows)) {
      let remaining = MAX_SNAPSHOT_SPANS;
      for (const row of rows.slice(-remaining).reverse()) {
        if (remaining <= 0) break;
        const record = object(row);
        const id = field(record.trace_id);
        if (!id || (!traces.has(id) && traces.size >= HISTORY_TRACE_LIMIT)) continue;
        const entry = traces.get(id) ?? { hops: new Map(), details: [] };
        traces.set(id, entry);
        const hasGroup = Array.isArray(record.spans) || Array.isArray(record.events);
        if (hasGroup) {
          const topThinking = field(record.thinking) ?? field(record.reasoning);
          if (topThinking) entry.details.push({ kind: "thinking", text: topThinking.trim() });
        }
        const rawItems = hasGroup
          ? [...(Array.isArray(record.spans) ? record.spans : []), ...(Array.isArray(record.events) ? record.events : [])]
          : [record];
        const items = rawItems.slice(-remaining);
        remaining -= Math.max(1, items.length);
        for (const item of items) {
          const span = object(item);
          const name = field(span.hop)?.toLowerCase();
          const hop = name === "hook" ? "hooks" : name === "daemon" ? "http" : name;
          const toolName = field(span.tool_name) ?? field(span.toolName) ?? field(span.name);
          const spanLabel = field(span.label) ?? toolName;
          if (hop && HOPS.includes(hop)) {
            const ms = span.duration_ms;
            const latency = typeof ms === "number" && Number.isFinite(ms) && ms >= 0 ? `${ms} ms` : "unknown";
            const error = field(span.error) ?? (span.status === "error" ? "error" : null);
            const values = entry.hops.get(hop) ?? [];
            values.push([spanLabel, latency, error].filter(Boolean).join(" · "));
            entry.hops.set(hop, values);
          }

          const kind = (field(span.kind) ?? field(span.type) ?? "").toLowerCase();
          const isThinkingEvent = kind === "thinking" || kind === "reasoning";
          const thinkingText = field(span.thinking) ?? field(span.reasoning) ??
            (isThinkingEvent ? field(span.detail) ?? field(span.text) ?? field(span.summary) ?? field(span.content) : null);
          if (thinkingText) entry.details.push({ kind: "thinking", text: thinkingText.trim() });

          const exitCode = parseExitCode(span);
          const stderr = parseStderr(span);
          const delegatePreview = extractDelegatePreview(span, hop, toolName, spanLabel);
          const rawTitle = spanLabel ?? field(span.title) ?? field(span.summary) ??
            (delegatePreview ? "delegate_task" : hop ?? (kind || "tool_call"));
          const stepTitle = clipCodePoints(collapseWhitespace(rawTitle), STEP_TITLE_MAX_CHARS);
          const argsPreview = extractArgsPreview(span, Boolean(delegatePreview), isThinkingEvent, stepTitle);
          if (exitCode !== null || stderr !== null || delegatePreview !== null || argsPreview !== null) {
            entry.details.push({ kind: "step", title: stepTitle, exitCode, stderr, delegatePreview, argsPreview });
          }
        }
      }
    }
    return { summary, windowText, traces, empty: Array.isArray(rows) && rows.length === 0 };
  }

  // load(signal) resolves to a snapshot. Call destroy() before removing the mount.
  function mount(root, load) {
    const doc = root.ownerDocument;
    function element(tag, text, className, styles) {
      const node = doc.createElement(tag);
      if (className) node.className = className;
      if (text !== undefined) node.textContent = text;
      if (styles) Object.assign(node.style, styles);
      return node;
    }
    function button(text, handler, className, styles) {
      const node = element("button", text, className, styles);
      node.type = "button";
      node.onclick = handler;
      return node;
    }
    const card = element("section", undefined, undefined, {
      overflowWrap: "anywhere", maxWidth: "100%", minWidth: "0", boxSizing: "border-box",
    });
    card.setAttribute("aria-label", "Trace inspector");
    const body = element("div", undefined, undefined, { minWidth: "0" });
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

    function renderThinking(detail, request) {
      const wrap = element("div", undefined, "fw-trace-thinking", {
        minWidth: "0", maxWidth: "100%", marginTop: "6px",
      });
      const clipped = clipWordBoundary(detail.text, THINKING_CLIP_CHARS);
      const textNode = element("p", clipped.preview, "fw-trace-thinking-text", {
        margin: "0", whiteSpace: "pre-wrap", overflowWrap: "anywhere", wordBreak: "break-word",
      });
      wrap.append(textNode);
      if (clipped.clipped) {
        const textId = `fw-trace-thinking-${++nextControlId}`;
        textNode.id = textId;
        let expanded = false;
        const toggle = button("Expand thinking", () => {
          if (destroyed || request.signal.aborted) return;
          expanded = !expanded;
          toggle.setAttribute("aria-expanded", String(expanded));
          toggle.textContent = expanded ? "Collapse thinking" : "Expand thinking";
          textNode.textContent = expanded ? clipped.full : clipped.preview;
        }, "fw-trace-thinking-toggle", { marginTop: "4px" });
        toggle.setAttribute("aria-expanded", "false");
        toggle.setAttribute("aria-controls", textId);
        wrap.append(toggle);
      }
      return wrap;
    }

    function renderStep(detail, request) {
      const row = element("div", undefined, "fw-trace-step", {
        display: "flex", flexWrap: "wrap", alignItems: "baseline",
        gap: "4px 8px", minWidth: "0", maxWidth: "100%", marginTop: "6px",
      });
      row.append(element("span", detail.title, "fw-trace-step-title", {
        fontWeight: "600", minWidth: "0", overflowWrap: "anywhere",
      }));

      if (detail.exitCode !== null) {
        const badge = element("span", `exit ${detail.exitCode}`, "fw-trace-exit-badge", {
          display: "inline-block", padding: "1px 6px", borderRadius: "999px",
          fontFamily: MONO_FONT, fontSize: "11px", fontWeight: "600",
          color: "var(--fw-bad, #f2686b)", border: "1px solid var(--fw-bad, #f2686b)", whiteSpace: "nowrap",
        });
        badge.dataset.exitCode = String(detail.exitCode);
        row.append(badge);
      }
      if (detail.delegatePreview !== null) {
        row.append(element("span", detail.delegatePreview, "fw-trace-delegate-preview", {
          minWidth: "0", maxWidth: "100%", overflowWrap: "anywhere", wordBreak: "break-word",
        }));
      }
      if (detail.argsPreview !== null) {
        row.append(element("span", `args: ${detail.argsPreview}`, "fw-trace-args-preview", {
          fontFamily: MONO_FONT, fontSize: "12px", minWidth: "0",
          maxWidth: "100%", overflowWrap: "anywhere", wordBreak: "break-word",
        }));
      }
      if (detail.stderr !== null) {
        const stderrWrap = element("div", undefined, "fw-trace-stderr", {
          flexBasis: "100%", minWidth: "0", maxWidth: "100%",
        });
        const stderrId = `fw-trace-stderr-${++nextControlId}`;
        const pre = element("pre", detail.stderr, "fw-trace-stderr-body", {
          margin: "4px 0 0", padding: "6px 8px", maxWidth: "100%", minWidth: "0",
          boxSizing: "border-box", whiteSpace: "pre-wrap", overflowWrap: "anywhere",
          overflowX: "auto", fontFamily: MONO_FONT, fontSize: "11.5px",
        });
        pre.id = stderrId;
        pre.hidden = true;
        let open = false;
        const toggle = button("Show stderr", () => {
          if (destroyed || request.signal.aborted) return;
          open = !open;
          toggle.setAttribute("aria-expanded", String(open));
          toggle.textContent = open ? "Hide stderr" : "Show stderr";
          pre.hidden = !open;
        }, "fw-trace-stderr-toggle");
        toggle.setAttribute("aria-expanded", "false");
        toggle.setAttribute("aria-controls", stderrId);
        stderrWrap.append(toggle, pre);
        row.append(stderrWrap);
      }
      return row;
    }

    function trace(id, entry, request) {
      const row = element("article", undefined, undefined, { minWidth: "0", maxWidth: "100%" });
      const code = element("code", id, undefined, { userSelect: "all" });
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
      const grid = element("dl", undefined, undefined, {
        display: "grid", gridTemplateColumns: "repeat(auto-fit, minmax(min(100%, 7rem), 1fr))", minWidth: "0",
      });
      for (const hop of HOPS) {
        const cell = element("div", undefined, undefined, { minWidth: "0" });
        const value = element("dd", entry.hops.get(hop)?.join(", ") ?? "unknown", undefined, {
          margin: "0", minWidth: "0", overflowWrap: "anywhere",
        });
        cell.append(element("dt", hop), value);
        grid.append(cell);
      }
      row.append(code, " ", copy, feedback, grid);
      if (entry.details.length) {
        const list = element("div", undefined, "fw-trace-events", { minWidth: "0", maxWidth: "100%" });
        for (const item of entry.details) {
          list.append(item.kind === "thinking" ? renderThinking(item, request) : renderStep(item, request));
        }
        row.append(list);
      }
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
        else body.append(element("p", `Newest first · Up to ${HISTORY_TRACE_LIMIT} traces`));
        for (const [id, entry] of traces) body.append(trace(id, entry, request));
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
