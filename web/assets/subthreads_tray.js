// Subthreads tray: a collapsible list of every running and finished child of the
// active chat, pinned to the top of the transcript stream. Inline spawn cards stay
// in the stream; the tray is the one place that keeps all of them reachable.
(function (root) {
  "use strict";
  // Show the search box once the list is long enough to scan.
  const FILTER_MIN_ROWS = 8;
  const OPEN_KEY = "fw_subthreads_tray_open_v1";
  const trays = new WeakMap();

  function storedOpen() {
    try { return root.localStorage?.getItem(OPEN_KEY) === "1"; } catch { return false; }
  }
  function storeOpen(open) {
    try { root.localStorage?.setItem(OPEN_KEY, open ? "1" : "0"); } catch { /* private mode */ }
  }
  const agentId = agent => String(agent?.id ?? agent?.subagent_id ?? agent?.child_thread_id ?? "");
  const agentTitle = agent => String(agent?.role || agent?.title || agent?.id || agent?.subagent_id || "Subagent");

  function create(doc, tid) {
    const el = doc.createElement("section");
    el.className = "fw-subthreads-tray";
    el.dataset.threadId = String(tid ?? "");
    const toggle = doc.createElement("button");
    toggle.type = "button";
    toggle.className = "fw-subthreads-toggle";
    const label = doc.createElement("span");
    label.className = "fw-subthreads-label";
    label.textContent = "Subthreads";
    const count = doc.createElement("span");
    count.className = "fw-subthreads-count";
    const running = doc.createElement("span");
    running.className = "fw-subthreads-running";
    const chevron = doc.createElement("span");
    chevron.className = "fw-subthreads-chevron";
    chevron.setAttribute("aria-hidden", "true");
    toggle.append(label, count, running, chevron);
    const body = doc.createElement("div");
    body.className = "fw-subthreads-body";
    body.id = "fwSubthreadsBody" + Math.random().toString(36).slice(2, 10);
    toggle.setAttribute("aria-controls", body.id);
    const search = doc.createElement("input");
    search.type = "search";
    search.className = "fw-subthreads-filter";
    search.placeholder = "Filter subthreads";
    search.setAttribute("aria-label", "Filter subthreads");
    const list = doc.createElement("div");
    list.className = "fw-subthreads-list";
    const note = doc.createElement("div");
    note.className = "fw-subthreads-note";
    body.append(search, list, note);
    el.append(toggle, body);
    const state = { el, tid: String(tid ?? ""), agents: new Map(), opts: {}, toggle, count, running, body, search, list, note };
    const setOpen = open => {
      el.classList.toggle("is-open", open);
      toggle.setAttribute("aria-expanded", String(open));
      body.hidden = !open;
    };
    setOpen(storedOpen());
    toggle.addEventListener("click", () => {
      const open = !el.classList.contains("is-open");
      setOpen(open);
      storeOpen(open);
      if (open) paint(state);
      else state.list.replaceChildren();
    });
    search.addEventListener("input", () => paint(state));
    return state;
  }

  function row(doc, agent, info, opts, now) {
    const T = root.fwThreadTranscript;
    const item = doc.createElement("button");
    item.type = "button";
    item.className = "fw-subthreads-row";
    item.dataset.subagentId = agentId(agent);
    const led = doc.createElement("span");
    led.className = "led " + (info.tone || "muted");
    const name = doc.createElement("span");
    name.className = "fw-subthreads-title";
    name.textContent = agentTitle(agent);
    name.title = name.textContent;
    const badge = doc.createElement("span");
    badge.className = "fw-chat-subagent-status is-" + (info.tone || "muted");
    badge.textContent = info.label || "Unknown";
    const meta = doc.createElement("span");
    meta.className = "fw-subthreads-meta mono";
    const model = doc.createElement("span");
    model.textContent = agent.model ? agent.model + " · " : "";
    // Same clock class as the inline cards, so the stream's tick advances running rows.
    const clock = doc.createElement("span");
    clock.className = "fw-chat-subagent-elapsed";
    clock.textContent = T?.elapsed ? T.elapsed(agent, info.running, now) : "";
    const start = T?.time ? T.time(agent.started_at ?? agent.created_at) : NaN;
    if (info.running && Number.isFinite(start)) clock.dataset.startedMs = String(start);
    meta.append(model, clock);
    item.append(led, name, badge, meta);
    const open = opts.open?.(agent);
    if (typeof open === "function") item.addEventListener("click", open);
    else item.disabled = true;
    return item;
  }

  function group(doc, title, rows) {
    const wrap = doc.createElement("div");
    wrap.className = "fw-subthreads-group";
    const head = doc.createElement("div");
    head.className = "fw-subthreads-group-head";
    head.textContent = title + " (" + rows.length + ")";
    wrap.append(head, ...rows);
    return wrap;
  }

  function paint(state, now = Date.now()) {
    const doc = state.el.ownerDocument;
    const describe = state.opts.describe || (() => ({ label: "", tone: "muted", running: false }));
    const all = [...state.agents.values()].map(agent => ({ agent, info: describe(agent) }));
    const runningCount = all.filter(x => x.info.running).length;
    const total = Math.max(Number(state.opts.total) || 0, all.length);
    state.count.textContent = String(total);
    state.running.textContent = runningCount ? runningCount + " running" : "";
    state.running.hidden = !runningCount;
    if (state.body.hidden) return;
    state.search.hidden = all.length < FILTER_MIN_ROWS;
    const query = state.search.hidden ? "" : state.search.value.trim().toLowerCase();
    const shown = query
      ? all.filter(({ agent, info }) => [agentTitle(agent), agent.model, info.label, agentId(agent)]
        .some(v => String(v ?? "").toLowerCase().includes(query)))
      : all;
    const live = shown.filter(x => x.info.running).map(x => row(doc, x.agent, x.info, state.opts, now));
    // Idle (queued or waiting) children are not running: they get their own group.
    const idle = shown.filter(x => !x.info.running && x.info.idle).map(x => row(doc, x.agent, x.info, state.opts, now));
    const done = shown.filter(x => !x.info.running && !x.info.idle).map(x => row(doc, x.agent, x.info, state.opts, now));
    const groups = [];
    if (live.length) groups.push(group(doc, "Running", live));
    if (idle.length) groups.push(group(doc, "Idle", idle));
    if (done.length) groups.push(group(doc, "Completed", done));
    state.list.replaceChildren(...groups);
    const notes = [];
    if (query && !shown.length) notes.push("No subthreads match \u201c" + state.search.value.trim() + "\u201d.");
    if (state.opts.truncated || total > all.length) notes.push("Showing the newest " + all.length + " of " + total + ".");
    state.note.textContent = notes.join(" ");
    state.note.hidden = !notes.length;
  }

  // Build or reuse the tray for this stream and thread. Call before the stream is
  // cleared; reattach the returned element with mount() afterwards.
  function render(stream, tid, agents, opts = {}) {
    if (!stream?.ownerDocument) return null;
    const list = Array.isArray(agents) ? agents : [];
    let state = trays.get(stream);
    if (!state || state.tid !== String(tid ?? "")) {
      state = create(stream.ownerDocument, tid);
      trays.set(stream, state);
    }
    const doc = stream.ownerDocument;
    state.refocus = doc.activeElement === state.search
      ? [state.search.selectionStart, state.search.selectionEnd] : null;
    state.agents = new Map(list.map(agent => [agentId(agent) || Math.random().toString(36), agent]));
    state.opts = opts;
    paint(state);
    state.el.hidden = !state.agents.size;
    return state.el;
  }

  function mount(stream, el) {
    if (!stream || !el) return;
    stream.prepend(el);
    const state = trays.get(stream);
    if (state?.el === el && state.refocus) {
      state.search.focus();
      try { state.search.setSelectionRange(...state.refocus); } catch { /* non-text input */ }
      state.refocus = null;
    }
  }

  // Merge one live update into the tray of the stream's current thread.
  function upsert(stream, tid, agent, opts) {
    if (!stream?.ownerDocument || !agentId(agent)) return false;
    const threadKey = String(tid ?? "");
    let state = trays.get(stream);
    if (!state) {
      state = create(stream.ownerDocument, threadKey);
      trays.set(stream, state);
    } else if (state.tid !== threadKey) {
      return false;
    }
    const added = !state.agents.has(agentId(agent));
    state.agents.set(agentId(agent), agent);
    const total = (Number(state.opts.total) || 0) + (added ? 1 : 0);
    state.opts = {
      ...state.opts,
      ...opts,
      total: Math.max(total, state.agents.size),
      truncated: opts?.truncated === true || state.opts.truncated === true,
    };
    paint(state);
    state.el.hidden = false;
    if (!state.el.isConnected) mount(stream, state.el);
    return true;
  }

  root.fwSubthreadsTray = { render, mount, upsert, FILTER_MIN_ROWS };
})(globalThis);
