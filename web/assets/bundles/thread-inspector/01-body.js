(function () {
  function inspectorFor(node) {
    const pane = node?.dataset?.rdrawerPane;
    if (!pane) return node;
    return {
      get open() { return !node.hidden && node.closest("#inboxBackdrop")?.classList.contains("is-open"); },
      showModal() { window.__fwOpenRightDrawer?.(pane); },
      close() { if (this.open) window.__fwCloseRightDrawer?.(); },
      addEventListener(...args) { node.addEventListener(...args); },
    };
  }
  const dlg = inspectorFor(document.getElementById("fwThreadInspectorDialog"));
  const body = document.getElementById("fwTiBody");
  const meta = document.getElementById("fwTiMeta");
  const filterBar = document.getElementById("fwTiFilterBar");
  const openBtn = document.getElementById("openThreadInspectorBtn");
  const closeBtn = document.getElementById("fwTiCloseBtn");
  const refreshBtn = document.getElementById("fwTiRefreshBtn");
  const searchInput = document.getElementById("fwTiSearchInput");
  const searchClearBtn = document.getElementById("fwTiSearchClearBtn");
  const ragBar = document.getElementById("fwTiRagBar");
  if (!dlg || !body) return;

  let currentFilter = "all";
  let currentThreads = [];
  let agents = [];
  let agentTimes = new Map();
  const pendingStops = new Set();
  const AGENT_CLOCK_MS = 1000;
  const secondsPerMinute = 60;
  const minutesPerHour = 60;
  const activeStates = new Set(["running", "working", "starting", "active", "in_progress"]);
  const statusLabels = {
    working: "Working", completed: "Completed", failed: "Failed", waiting: "Waiting",
    cancelled: "Cancelled", blocked: "Blocked", no_change: "No change", continued: "Continued"
  };
  const terminalAgentStates = new Set(["completed", "failed", "cancelled", "blocked", "no_change", "continued"]);
  const agentProviders = [
    [/codex|openai/i, "CO", "Codex"],
    [/claude|anthropic/i, "CL", "Claude"],
    [/antigravity|gemini|google/i, "AG", "Antigravity"],
    [/local|ollama|bonsai/i, "LO", "Local"]
  ];
  const agentStopErrors = new Map();
  let threadLoadSequence = 0;
  let detailLoadSequence = 0;
  let agentClock = null;
  let currentDetailId = null;
  let ragQuery = "";
  let ragDebounce = null;
  let ragSeq = 0;

  function renderRagHits(query, hits, sourceLabel, statsText) {
    stopAgentClock();
    detailLoadSequence += 1;
    currentDetailId = null;
    if (filterBar) filterBar.style.display = "flex";
    if (ragBar) ragBar.style.display = "flex";
    body.replaceChildren();
    const hdr = document.createElement("div");
    hdr.className = "mono";
    hdr.style.cssText = "font-size:11px;color:var(--ink-3);padding:4px 2px 10px;display:flex;justify-content:space-between;gap:8px;flex-wrap:wrap;";
    hdr.textContent = hits.length + (hits.length === 1 ? " match" : " matches") + " for \"" + query + "\" · " + sourceLabel + (statsText ? (" (" + statsText + ")") : "");
    body.appendChild(hdr);
    if (!hits.length) {
      const empty = document.createElement("div");
      empty.className = "live-empty-note";
      empty.textContent = "No matching thread messages found.";
      body.appendChild(empty);
      return;
    }
    hits.forEach((h) => {
      const card = document.createElement("div");
      card.className = "fw-ti-node";
      card.style.cursor = "pointer";
      card.addEventListener("click", () => loadDetail(h.thread_id));
      const head = document.createElement("div");
      head.className = "fw-ti-node-head";
      const left = document.createElement("div");
      left.className = "fw-ti-node-left";
      const led = document.createElement("span");
      led.className = "led accent";
      const title = document.createElement("span");
      title.className = "fw-ti-node-title";
      title.textContent = h.thread_title || h.thread_id;
      left.append(led, title);
      const right = document.createElement("div");
      right.className = "fw-ti-node-meta";
      if (h.role) {
        const rtag = document.createElement("span");
        rtag.className = "tag mono";
        rtag.textContent = h.role;
        right.appendChild(rtag);
      }
      if (typeof h.score === "number") {
        const stag = document.createElement("span");
        stag.className = "tag accent mono";
        stag.textContent = h.score.toFixed(2);
        right.appendChild(stag);
      }
      head.append(left, right);
      card.appendChild(head);
      if (h.snippet) {
        const snip = document.createElement("div");
        snip.style.cssText = "font-size:12px;line-height:1.45;color:var(--ink-2,#cbd5e1);padding:4px 12px 10px;white-space:pre-wrap;overflow-wrap:anywhere;";
        snip.textContent = h.snippet;
        card.appendChild(snip);
      }
      body.appendChild(card);
    });
  }

  function updateThreadSearch(q, debounce = false) {
    const seq = ++ragSeq;
    if (ragDebounce !== null) window.clearTimeout(ragDebounce);
    ragDebounce = null;
    ragQuery = String(q || "").trim();
    if (searchClearBtn) searchClearBtn.style.display = ragQuery ? "" : "none";
    if (!ragQuery) return renderTree();
    if (!debounce) return runThreadRagSearch(ragQuery, seq);
    ragDebounce = window.setTimeout(() => {
      if (seq !== ragSeq) return;
      ragDebounce = null;
      return runThreadRagSearch(ragQuery, seq);
    }, 220);
  }

  async function runThreadRagSearch(trimmed, seq) {
    try {
      const res = await fetch("/v1/rag/threads/search?q=" + encodeURIComponent(trimmed) + "&limit=20", { credentials: "same-origin" });
      if (seq !== ragSeq) return;
      if (res.ok) {
        const data = await res.json();
        if (seq !== ragSeq) return;
        const stats = (data.indexed_threads || 0) + " threads · " + (data.indexed_messages || 0) + " msgs";
        renderRagHits(trimmed, Array.isArray(data.hits) ? data.hits : [], "Thread RAG", stats);
        return;
      }
    } catch (_) {}
    if (seq !== ragSeq) return;
    // Fallback client-side search over loaded thread titles/summaries until daemon upgrades.
    const needle = trimmed.toLowerCase();
    const localHits = currentThreads
      .filter((t) => {
        const hay = [t.title, t.thread_id, t.summary, t.brief, t.model, t.provider].filter(Boolean).join(" ").toLowerCase();
        return hay.includes(needle);
      })
      .map((t) => ({
        thread_id: t.thread_id,
        thread_title: t.title || t.thread_id,
        role: t.status || "thread",
        snippet: t.summary || t.brief || ""
      }));
    renderRagHits(trimmed, localHits, "Local filter", currentThreads.length + " threads");
  }

  if (searchInput) {
    searchInput.addEventListener("input", () => {
      updateThreadSearch(searchInput.value, true);
    });
    searchInput.addEventListener("keydown", (e) => {
      if (e.key === "Enter") {
        e.preventDefault();
        updateThreadSearch(searchInput.value);
      }
    });
  }
  if (searchClearBtn) {
    searchClearBtn.addEventListener("click", () => {
      if (searchInput) searchInput.value = "";
      updateThreadSearch("");
    });
  }
  let menuHistoryDepth = 0;
  let closingFromPopstate = false;

  function pushMenuHistory(kind) {
    try {
      menuHistoryDepth += 1;
      history.pushState({ fwMenuOverlay: true, fwMenuKind: kind, fwMenuDepth: menuHistoryDepth }, "", location.href);
    } catch (_) {}
  }

  function popMenuHistoryIfNeeded() {
    if (closingFromPopstate) return;
    if (menuHistoryDepth > 0 && history.state && history.state.fwMenuOverlay) {
      menuHistoryDepth = Math.max(0, menuHistoryDepth - 1);
      try { history.back(); } catch (_) {}
    }
  }

  // Intercept any non-main <dialog>.showModal() so mobile/browser Back closes that menu first.
  const _origShowModal = HTMLDialogElement.prototype.showModal;
  if (_origShowModal && !HTMLDialogElement.prototype.__fwBackPatched) {
    HTMLDialogElement.prototype.__fwBackPatched = true;
    HTMLDialogElement.prototype.showModal = function () {
      const wasOpen = this.open;
      const res = _origShowModal.apply(this, arguments);
      if (!wasOpen && this.id !== "orchPageOverlay") {
        pushMenuHistory(this.id || "dialog");
      }
      return res;
    };
  }

  window.__fwHandleMenuBack = function () {
    // 1. Inside Ephemeral Threads & Subagents detail -> go back to All Threads list
    if (dlg.open && currentDetailId) {
      menuHistoryDepth = Math.max(0, menuHistoryDepth - 1);
      renderTree();
      return true;
    }
    // 2. Ephemeral Threads & Subagents list -> close inspector
    if (dlg.open) {
      menuHistoryDepth = Math.max(0, menuHistoryDepth - 1);
      closingFromPopstate = true;
      try { dlg.close(); } finally { closingFromPopstate = false; }
      return true;
    }
    // 3. Any other open <dialog> menu (Settings, Fleet, Picker, etc.) -> close topmost
    const openDialogs = Array.from(document.querySelectorAll("dialog[open]")).filter((d) => d.id !== "orchPageOverlay");
    if (openDialogs.length) {
      menuHistoryDepth = Math.max(0, menuHistoryDepth - 1);
      const top = openDialogs[openDialogs.length - 1];
      closingFromPopstate = true;
      try { top.close(); } finally { closingFromPopstate = false; }
      return true;
    }
    // 4. Mobile drawer / open menu popover if present
    const openMenu = document.querySelector(".drawer.is-open, .mobile-menu.is-open, [data-menu-open='true']");
    if (openMenu) {
      menuHistoryDepth = Math.max(0, menuHistoryDepth - 1);
      openMenu.classList.remove("is-open");
      openMenu.removeAttribute("data-menu-open");
      return true;
    }
    return false;
  };

  function statusTone(st) {
    const s = String(st || "").toLowerCase();
    if (s === "running" || s === "starting" || s === "no_change" || s === "continued") return "ok";
    if (s === "failed" || s === "error" || s === "blocked") return "danger";
    if (s === "cancelled" || s === "aborted") return "amber";
    return "muted";
  }

  let threadClock, threadDay;
  function formatThreadClock(d) {
    threadClock ??= new Intl.DateTimeFormat([], { hour: "numeric", minute: "2-digit" });
    return threadClock.format(d);
  }

  function fmtTime(iso) {
    if (!iso) return "";
    const d = new Date(iso);
    if (isNaN(d.getTime())) return "";
    return formatThreadClock(d);
  }

  function fmtThreadTime(node) {
    const iso = node.updated_at || node.completed_at || node.started_at || node.created_at;
    if (!iso) return "";
    const d = new Date(iso);
    if (isNaN(d.getTime())) return "";
    const now = new Date();
    const sameDay = d.getFullYear() === now.getFullYear() && d.getMonth() === now.getMonth() && d.getDate() === now.getDate();
    const clock = formatThreadClock(d);
    if (sameDay) return clock;
    threadDay ??= new Intl.DateTimeFormat([], { month: "short", day: "numeric" });
    const day = threadDay.format(d);
    return day + " · " + clock;
  }

  function isScheduledNode(node) {
    if (node.scheduled || node.schedule_id || node.cron) return true;
    const t = String(node.title || node.name || "").trim().toLowerCase();
    if (!t || t === "main orchestrator") return false;
    return /^(\[sched\]|hourly |daily |weekly |6h |12h |30m |online research|clean old merged worktrees|notify once at )/.test(t);
  }

  function renderSubNode(sub, depth, onOpen = loadDetail) {
    const wrap = document.createElement("div");
    const row = document.createElement("button");
    row.type = "button";
    row.className = "fw-ti-sub-row";
    const left = document.createElement("div");
    left.className = "fw-ti-node-left";
    const led = document.createElement("span");
    led.className = "led " + classifySubStatus(sub).tone;
    const title = document.createElement("span");
    title.className = "fw-ti-node-title";
    title.textContent = sub.title || sub.thread_id;
    left.append(led, title);
    const right = document.createElement("div");
    right.className = "fw-ti-node-meta";
    const tsText = fmtThreadTime(sub);
    if (tsText) {
      const ts = document.createElement("span");
      ts.className = "mono";
      ts.style.cssText = "font-size:10.5px;color:var(--ink-3);white-space:nowrap;";
      ts.textContent = tsText;
      ts.title = sub.updated_at || sub.completed_at || sub.started_at || "";
      right.appendChild(ts);
    }
    const pTag = document.createElement("span");
    pTag.className = "tag mono";
    pTag.textContent = sub.model || sub.provider || "worker";
    const sTag = document.createElement("span");
    sTag.className = "tag mono " + classifySubStatus(sub).tone;
    sTag.textContent = classifySubStatus(sub).label;
    right.append(pTag, sTag);
    row.append(left, right);
    row.addEventListener("click", () => onOpen(sub.thread_id || sub.subagent_id));
    wrap.appendChild(row);
    const kids = (sub.children || []).filter(c => currentFilter === "all" ||
      classifySubStatus(c).bucket === (currentFilter === "running" ? "in_progress" : "done"));
    if (kids.length && depth < 3) {
      const subList = document.createElement("div");
      subList.className = "fw-ti-sub-list";
      kids.forEach((k) => subList.appendChild(renderSubNode(k, depth + 1, onOpen)));
      wrap.appendChild(subList);
    }
    return wrap;
  }

  function agentStatus(node) {
    const status = String(node.status || node.state || "").trim().toLowerCase();
    if (activeStates.has(status)) return "working";
    if (terminalAgentStates.has(status)) return status;
    if (["error", "errored"].includes(status)) return "failed";
    if (["canceled", "aborted"].includes(status)) return "cancelled";
    if (["complete", "done", "finished", "succeeded", "success"].includes(status)) return "completed";
    if (!status && Array.isArray(node.messages)) {
      const latest = node.messages[node.messages.length - 1];
      if (latest && latest.role === "assistant" && !latest.partial) return "completed";
    } else if (!status && Number(node.message_count) > 0) return "completed"; // slim list row
    return "waiting";
  }

  function deriveDelegateTitle(delegate, thread) {
    const explicit = delegate && (delegate.title || delegate.role || delegate.name)
      || (thread && thread.title);
    if (explicit && String(explicit).trim()) return String(explicit).trim();
    const packet = delegate && delegate.task_packet;
    const raw = (delegate && delegate.prompt)
      || (packet && (packet.title || packet.goal || packet.prompt))
      || (thread && thread.prompt)
      || (delegate && delegate.summary)
      || "";
    const firstLine = String(raw)
      .split(/\r?\n/)
      .map((line) => line.replace(/^[\s#>*\-]+/, "").replace(/\s+/g, " ").trim())
      .find(Boolean);
    if (firstLine) {
      return firstLine.length > 64 ? firstLine.slice(0, 63).trimEnd() + "…" : firstLine;
    }
    return (delegate && delegate.id) || "Subagent";
  }

  function deriveDelegateEffort(node) {
    return String(
      (node && (node.effort || node.reasoning_effort || (node.task_packet && node.task_packet.effort))) || ""
    ).trim();
  }

  function collectAgentRows(threads, delegates) {
    const rows = new Map();
    function collect(node, parentId) {
      const id = node.thread_id || node.subagent_id || node.id;
      if (!id || rows.has(id)) return;
      rows.set(id, Object.assign({}, node, { thread_id: id, parent_thread_id: node.parent_thread_id || parentId }));
      (node.children || []).forEach((child) => collect(child, id));
    }
    threads.forEach((thread) => collect(thread, null));
    const nextTimes = new Map();
    delegates.forEach((delegate) => {
      const id = delegate.id;
      if (!id) return;
      const status = agentStatus(delegate);
      const start = delegate.started_at || delegate.created_at || agentTimes.get(id)
        || (status === "working" ? delegate.updated_at : null);
      if (start) nextTimes.set(id, start);
      const thread = rows.get(id) || {};
      rows.set(id, Object.assign({}, thread, delegate, {
        thread_id: id,
        parent_thread_id: delegate.parent_thread_id || delegate.thread_id || thread.parent_thread_id,
        delegate_id: id,
        title: deriveDelegateTitle(delegate, thread),
        status,
        started_at: start
      }));
    });
    agentTimes = nextTimes;
    return Array.from(rows.values());
  }

  function agentElapsed(node, status, now) {
    const start = Date.parse(node.started_at || (node.completed_at || node.finished_at ? node.created_at : "") || "");
    // Persisted delegates use updated_at for the terminal transition, even after reload.
    const terminal = (node.delegate_id && node.updated_at) || node.completed_at || node.finished_at || node.updated_at;
    const end = status === "working" ? now : Date.parse(terminal || "");
    if (status === "waiting" || !Number.isFinite(start) || !Number.isFinite(end)) return "—";
    if (end < start && status !== "working") return "—";
    const total = Math.floor(Math.max(0, end - start) / AGENT_CLOCK_MS);
    const minutes = Math.floor(total / secondsPerMinute);
    const seconds = total % secondsPerMinute;
    if (minutes >= minutesPerHour) {
      return Math.floor(minutes / minutesPerHour) + "h " + String(minutes % minutesPerHour).padStart(2, "0") + "m";
    }
    return minutes ? minutes + "m " + seconds + "s" : seconds + "s";
  }

  function redactAgentPreview(value) {
    return String(value || "")
      .replace(/-----BEGIN(?:\s+[A-Z0-9]+)*\s+PRIVATE\s+KEY(?:\s+BLOCK)?-----[\s\S]*?(?:-----END(?:\s+[A-Z0-9]+)*\s+PRIVATE\s+KEY(?:\s+BLOCK)?-----|$)/gi, "[REDACTED]")
      .replace(/\b(Bearer\s+)[A-Za-z0-9._~+/=-]+/gi, "$1[REDACTED]")
      .replace(/(Authorization\s*[:=]\s*["']?Basic\s+)[A-Za-z0-9+/=-]+/gi, "$1[REDACTED]")
      .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)([^\s/@:]+:[^\s/@]+@)/g, "$1[REDACTED]@")
      .replace(/(\b[A-Za-z0-9_-]*(?:api[_-]?key|token|secret|password)["']?\s*[:=]\s*)(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s&;,)"'}\]]+)/gi, "$1[REDACTED]")
      .replace(new RegExp(
        "\\b(?:eyJ[A-Za-z0-9_-]+\\.[A-Za-z0-9_-]+\\.[A-Za-z0-9_-]+|sk-[A-Za-z0-9_-]{8,}|gh[pours]_[A-Za-z0-9]{8,}|" +
        "github_pat_[A-Za-z0-9]{8,}|xox[baprs]-[A-Za-z0-9-]{8,}|AIza[0-9A-Za-z_-]{16,}|(?:AKIA|ASIA)[0-9A-Z]{12,}|" +
        "dp\\.[a-z0-9_-]+\\.[A-Za-z0-9._-]{8,})\\b",
        "g"), "[REDACTED]");
  }
  window.redactAgentPreview = redactAgentPreview;
