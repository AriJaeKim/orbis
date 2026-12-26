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
    const more = doc.createElement("button");
    more.type = "button";
    more.className = "mini-btn fw-subthreads-more";
    more.hidden = true;
    body.append(search, list, note, more);
    el.append(toggle, body);
    const state = { el, tid: String(tid ?? ""), agents: new Map(), opts: {}, live: new Set(), groups: new Map(),
      toggle, count, running, body, search, list, note, more,
      // Cursor of the next older page, and whether the reader already asked for one.
      next: null, paged: false, loading: false, unlisted: 0 };
    more.addEventListener("click", () => loadOlder(state));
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
      else {
        state.list.replaceChildren();
        for (const wrap of state.groups.values()) wrap.replaceChildren(wrap.firstChild);
      }
    });
    search.addEventListener("input", () => paint(state));
    return state;
  }

  function makeRow(doc, id) {
    const item = doc.createElement("button");
    item.type = "button";
    item.className = "fw-subthreads-row";
    item.dataset.subagentId = id;
    const led = doc.createElement("span");
    const name = doc.createElement("span");
    name.className = "fw-subthreads-title";
    const badge = doc.createElement("span");
    const meta = doc.createElement("span");
    meta.className = "fw-subthreads-meta mono";
    const model = doc.createElement("span");
    const clock = doc.createElement("span");
    clock.className = "fw-chat-subagent-elapsed";
    meta.append(model, clock);
    item.append(led, name, badge, meta);
    const view = { item, led, name, badge, model, clock };
    item.addEventListener("click", event => view.open?.call(item, event));
    return view;
  }

  function text(el, value) {
    if (el.textContent !== value) el.textContent = value;
  }

  function row(state, entry, now) {
    const { agent, info } = entry;
    const view = entry.view ||= makeRow(state.el.ownerDocument, agentId(agent));
    const { item, led, name, badge, model, clock } = view;
    const tone = info.tone || "muted";
    if (tone !== view.tone) {
      led.className = "led " + tone;
      badge.className = "fw-chat-subagent-status is-" + tone;
      view.tone = tone;
    }
    const title = agentTitle(agent);
    if (name.title !== title) name.title = name.textContent = title;
    text(badge, info.label || "Unknown");
    text(model, agent.model ? agent.model + " · " : "");
    const T = root.fwThreadTranscript;
    text(clock, T?.elapsed ? T.elapsed(agent, info.running, now) : "");
    const start = info.running && T?.time ? T.time(agent.started_at ?? agent.created_at) : NaN;
    if (Number.isFinite(start)) {
      if (clock.dataset.startedMs !== String(start)) clock.dataset.startedMs = String(start);
    } else if (clock.hasAttribute("data-started-ms")) clock.removeAttribute("data-started-ms");
    const open = state.opts.open?.(agent);
    view.open = typeof open === "function" ? open : null;
    if (item.disabled !== !view.open) item.disabled = !view.open;
    return item;
  }

  // Preserve matching nodes, including focus, when a poll returns the same order.
  function place(parent, nodes) {
    let next = parent.firstChild, kept;
    for (const node of nodes) {
      // A disappearing predecessor should not detach the remaining focused row.
      if (next && next !== node) {
        kept ||= new Set(nodes);
        while (next && !kept.has(next)) {
          const stale = next;
          next = next.nextSibling;
          stale.remove();
        }
      }
      if (node === next) next = next.nextSibling;
      else parent.insertBefore(node, next);
    }
    while (next) {
      const stale = next;
      next = next.nextSibling;
      stale.remove();
    }
  }

  // A long group mounts one page at a time; the rest waits behind "Show more".
  const PAGE_ROWS = 30;
  function group(state, title, entries, now) {
    let wrap = state.groups.get(title);
    if (!wrap) {
      const doc = state.el.ownerDocument;
      wrap = doc.createElement("div");
      wrap.className = "fw-subthreads-group";
      const head = doc.createElement("div");
      head.className = "fw-subthreads-group-head";
      wrap.append(head);
      state.groups.set(title, wrap);
    }
    text(wrap.firstChild, title + " (" + entries.length + ")");
    const limit = wrap.limit || PAGE_ROWS;
    const rows = entries.slice(0, limit).map(entry => row(state, entry, now));
    if (entries.length > limit) {
      if (!wrap.more) {
        wrap.more = wrap.ownerDocument.createElement("button");
        wrap.more.type = "button";
        wrap.more.className = "mini-btn fw-show-more";
        wrap.more.addEventListener("click", () => {
          wrap.limit = (wrap.limit || PAGE_ROWS) + PAGE_ROWS;
          paint(state);
        });
      }
      text(wrap.more, "Show " + Math.min(PAGE_ROWS, entries.length - limit) + " more");
      rows.push(wrap.more);
    }
    place(wrap, [wrap.firstChild, ...rows]);
    return wrap;
  }

  // Running children the daemon counted but no loaded page lists yet.
  function countUnlisted(state) {
    const { running, total } = state.opts;
    const capacity = Number.isFinite(total) ? Math.max(0, total - state.agents.size) : Infinity;
    state.unlisted = Math.min(capacity, Math.max(0, (Number(running) || 0) - state.live.size));
  }

  async function loadOlder(state) {
    if (state.retired || state.loading || !state.next || !state.opts.older) return;
    state.loading = true;
    // A late page must not reinsert a child removed by a live 404 or 410.
    state.removedWhileLoading = new Set();
    let failed = false;
    paint(state);
    try {
      const snapshot = state.opts;
      const page = await snapshot.older(state.next);
      if (state.retired) return;
      if (!Array.isArray(page?.agents)) throw new Error("Invalid subthread page");
      state.paged = true;
      state.next = page.next || null;
      // A live update or new history snapshot replaces opts while the page is in flight.
      if (state.opts === snapshot && !state.removedWhileLoading.size) {
        state.opts = { ...snapshot, total: page.total ?? snapshot.total, running: page.running ?? snapshot.running };
        // The returned total can include workers born while this page was in flight.
        if (Number.isFinite(page.total)) state.snapshotAtMs = Date.now();
      }
      for (const agent of page.agents) {
        const key = agentId(agent) || Symbol();
        if (!state.agents.has(key) && !state.removedWhileLoading.has(key)) put(state, key, agent, null);
      }
      countUnlisted(state);
      state.opts = { ...state.opts, running: state.live.size + state.unlisted };
    } catch { failed = true; }
    state.loading = false;
    state.removedWhileLoading = null;
    if (state.retired) return;
    paint(state);
    if (failed) text(state.more, "Older subthreads unavailable. Retry");
  }

  const bucket = info => info.running ? "Running" : info.idle ? "Idle" : "Completed";
  function put(state, key, agent, previous) {
    const info = state.opts.describe?.(agent) || {};
    const entry = { agent, info, view: previous?.view };
    state.agents.set(key, entry);
    if (info.running) state.live.add(key);
    else state.live.delete(key);
    return entry;
  }

  function paint(state, changed = null) {
    const size = state.agents.size;
    const total = Math.max(Number(state.opts.total) || 0, size);
    const running = state.live.size + state.unlisted;
    text(state.count, String(total));
    text(state.running, running ? running + " running" : "");
    if (state.running.hidden !== !running) state.running.hidden = !running;
    if (state.el.hidden !== !size) state.el.hidden = !size;
    if (state.body.hidden) return;
    const now = Date.now();
    if (state.search.hidden !== (size < FILTER_MIN_ROWS)) state.search.hidden = size < FILTER_MIN_ROWS;
    const query = state.search.hidden ? "" : state.search.value.trim().toLowerCase();
    if (changed?.view?.item.isConnected && !query && state.list.contains(changed.view.item)) {
      row(state, changed, now);
      return;
    }
    const rows = { Running: [], Idle: [], Completed: [] };
    for (const entry of state.agents.values()) {
      const { agent, info } = entry;
      if (query && ![agentTitle(agent), agent.model, info.label, agentId(agent)]
        .some(v => String(v ?? "").toLowerCase().includes(query))) continue;
      rows[bucket(info)].push(entry);
    }
    const groups = [];
    for (const [title, items] of Object.entries(rows)) {
      if (items.length) groups.push(group(state, title, items, now));
      else state.groups.delete(title);
    }
    place(state.list, groups);
    const notes = [];
    if (query && !groups.length) notes.push("No subthreads match \u201c" + state.search.value.trim() + "\u201d.");
    if ((state.opts.truncated && !state.paged) || total > size) notes.push("Showing the newest " + size + " of " + total + ".");
    text(state.note, notes.join(" "));
    if (state.note.hidden !== !notes.length) state.note.hidden = !notes.length;
    state.more.hidden = !state.next || !state.opts.older;
    state.more.disabled = state.loading;
    text(state.more, state.loading ? "Loading older subthreads\u2026" : "Load older subthreads");
  }

  function needsFreshTray(stream, state) {
    return !state || (state.el.parentNode !== stream && (state.paged || state.loading));
  }

  function replaceTray(stream, tid, previous) {
    if (previous) previous.retired = true;
    const state = create(stream.ownerDocument, tid);
    trays.set(stream, state);
    return state;
  }

  // Build or reuse the tray for this stream and thread. Call before the stream is
  // cleared; reattach the returned element with mount() afterwards.
  function render(stream, tid, agents, opts = {}) {
    if (!stream?.ownerDocument) return null;
    const list = Array.isArray(agents) ? agents : [];
    let state = trays.get(stream);
    if (opts.reset || needsFreshTray(stream, state) || state.tid !== String(tid ?? "")) {
      state = replaceTray(stream, tid, state);
    }
    state.snapshotAtMs = Date.now();
    const doc = stream.ownerDocument;
    state.refocus = doc.activeElement === state.search
      ? [state.search.selectionStart, state.search.selectionEnd] : null;
    state.focusedRow = state.el.contains(doc.activeElement) && doc.activeElement?.matches(".fw-subthreads-row")
      ? doc.activeElement : null;
    const previous = state.agents;
    state.agents = new Map();
    state.live.clear();
    state.opts = opts;
    for (const agent of list) {
      const key = agentId(agent) || Symbol();
      put(state, key, agent, previous.get(key));
    }
    if (state.paged) {
      // Keep pages the reader loaded. A refresh only returns running and newest rows.
      for (const [key, entry] of previous) {
        if (!state.agents.has(key)) put(state, key, entry.agent, entry);
      }
    } else state.next = opts.next || null;
    countUnlisted(state);
    paint(state);
    return state.el;
  }

  function mount(stream, el) {
    if (!stream || !el) return;
    if (stream.firstChild !== el) stream.prepend(el);
    const state = trays.get(stream);
    if (state?.el === el && state.focusedRow) {
      const row = state.focusedRow;
      state.focusedRow = null;
      if (!row.disabled && el.contains(row) && stream.ownerDocument.activeElement !== row) row.focus({ preventScroll: true });
    }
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
    if (state && state.tid !== threadKey) return false;
    if (needsFreshTray(stream, state)) state = replaceTray(stream, threadKey, state);
    const key = agentId(agent);
    const previous = state.agents.get(key);
    const before = state.opts;
    state.opts = {
      ...before,
      // Live rows supply display rules only. Paging belongs to the history snapshot.
      describe: opts?.describe ?? before.describe,
      open: opts?.open ?? before.open,
      truncated: opts?.truncated === true || before.truncated === true,
    };
    const sameRules = before.describe === state.opts.describe && before.open === state.opts.open;
    if (before.describe !== state.opts.describe) {
      for (const [id, entry] of state.agents) {
        if (id !== key) put(state, id, entry.agent, entry);
      }
    }
    const next = put(state, key, agent, previous);
    // New workers were never included in the snapshot, even if they finished before the first event.
    // Legacy rows without a start time can only be distinguished when every runner was already visible.
    const created = !previous && (root.fwThreadTranscript?.time || Date.parse)(agent.created_at ?? agent.started_at);
    const snapshotAtMs = opts?.snapshotAtMs ?? state.snapshotAtMs;
    const spawned = !previous && (Number.isFinite(created) ? created > snapshotAtMs : !state.unlisted && next.info.running);
    state.opts.total = Math.max((Number(before.total) || 0) + (spawned ? 1 : 0), state.agents.size);
    if (!previous && !spawned && state.unlisted) state.unlisted--;
    state.unlisted = Math.min(state.unlisted, state.opts.total - state.agents.size);
    state.opts.running = state.live.size + state.unlisted;
    const patch = sameRules && previous && bucket(next.info) === bucket(previous.info)
      && before.truncated === state.opts.truncated;
    if (!patch || !state.body.hidden) paint(state, patch ? next : null);
    if (!state.el.isConnected) mount(stream, state.el);
    return true;
  }

  function remove(stream, tid, id) {
    const state = trays.get(stream);
    if (!state || state.tid !== String(tid)) return false;
    const key = String(id);
    state.removedWhileLoading?.add(key);
    const entry = state.agents.get(key);
    if (!entry) return false;
    state.agents.delete(key);
    state.live.delete(key);
    entry.view?.item.remove();
    state.opts = { ...state.opts, total: Math.max(state.agents.size, (Number(state.opts.total) || 0) - 1),
      running: state.live.size + state.unlisted };
    paint(state);
    return true;
  }

  root.fwSubthreadsTray = { render, mount, upsert, remove, FILTER_MIN_ROWS };
})(globalThis);
