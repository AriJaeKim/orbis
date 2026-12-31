  window.__fwRefreshAppointment = (projectId, released) => {
    // bridgeRows() rebuilds the inventory from both caches, including older pages.
    if (released) {
      for (const row of [...t3Snapshot, ...t3Page]) {
        if (row.project_id === projectId && "t3:" + row.id === released) delete row.project_id;
      }
    }
    renderThreadList(allThreads, false);
    t3Render();
  };
  function t3Row(thread) {
    const row = t3Button("", () => loadThread("t3:" + thread.id, null, thread));
    const id = "t3:" + thread.id;
    row.dataset.chatTid = id;
    row._fwThreadAction = { ...thread, id, thread, persisted: true, running: thread.openRun || thread.status === "running" };
    const owner = window.FW_PROJECTS_API?.forThread(id);
    row.className = "fw-chats-thread-item" + (owner ? " fw-project-lead" : "") + (isScheduledThreadRecord(thread) ? " is-scheduled" : "");
    row.innerHTML = '<div class="fw-chats-thread-row1"><span class="tag">T3</span><span class="fw-chats-thread-title">' +
      (thread.parent_thread_id ? "↳ " : "") + esc(thread.title || thread.id) + '</span>' + (window.fwHost?.html(thread) || "") + '</div><div class="fw-chats-thread-snippet">' +
      esc(thread.preview || "") + '</div><div class="fw-chats-thread-meta">' +
      esc([thread.project, thread.status, thread.model || thread.provider, Number.isInteger(thread.subagents_count) && thread.subagents_count + " agents"].filter(Boolean).join(" / ")) + '</div>';
    if (owner) row.querySelector(".tag").textContent = owner.name + " · Project Orchestrator";
    return row;
  }
  function t3Recent() {
    const previous = listEl.querySelectorAll("[data-t3-recent]");
    const pinned = listEl.querySelectorAll('[data-chat-pinned="1"]');
    const lastPinned = pinned.length ? pinned[pinned.length - 1] : null;
    const anchorCandidate = lastPinned ? (lastPinned.closest?.(".fw-chats-thread-wrap") || lastPinned) : null;
    let anchor = anchorCandidate && anchorCandidate.parentNode === listEl ? anchorCandidate : null;
    // The local bridge belongs under this computer, even when a peer has pinned rows.
    const local = listEl.querySelector("[data-chat-local]");
    if (local) {
      anchor = local;
      for (let row = local.nextElementSibling; row && !row.hasAttribute("data-chat-computer"); row = row.nextElementSibling) {
        if (row.matches('[data-chat-pinned="1"]') || row.querySelector('[data-chat-pinned="1"]')) anchor = row;
      }
    }
    const placeRows = (nodes) => {
      if (!nodes.length) return;
      if (!anchor) { listEl.prepend(...nodes); return; }
      const before = anchor.nextSibling;
      for (const node of nodes) listEl.insertBefore(node, before);
    };
    const recent = [];
    if (!searchInput.value && (activeFilter === "running" || activeFilter === "all")) {
      const shown = new Set(Array.from(listEl.querySelectorAll("[data-chat-tid]:not([data-t3-recent])"),
        row => bareSubagentId(row.dataset.chatTid)));
      const running = activeFilter === "running";
      const slots = !running && shown.size ? Math.min(T3_RECENT_ROWS, THREAD_LIST_LIMIT - shown.size) : T3_RECENT_ROWS;
      for (const thread of running ? t3RunningThreads() : t3Page) {
        if (!running && recent.length >= slots) break;
        if (!thread?.id || thread.archived || shown.has(thread.id)) continue;
        shown.add(thread.id);
        recent.push(thread);
      }
      if (running && recent.length) listEl.querySelector(".live-empty-note")?.remove();
    }
    const versions = recent.map(t => JSON.stringify([t.id, t.parent_thread_id, t.title, t.preview, t.project, t.status,
      t.model, t.provider, t.subagents_count, t.pinned, t.starred, t.openRun, t.project_id, window.fwHost?.name(t),
      window.FW_PROJECTS_API?.forThread?.("t3:" + t.id)?.name, isScheduledThreadRecord(t)]));
    if (previous.length === recent.length && versions.every((v, i) => previous[i]._fwVersion === v)) {
      // The click must still open the latest thread metadata.
      recent.forEach((thread, i) => { previous[i].onclick = () => loadThread("t3:" + thread.id, null, thread); });
      let expected = anchor ? anchor.nextElementSibling : listEl.firstElementChild;
      if (!Array.from(previous).every((n) => { const ok = n === expected; expected = n.nextElementSibling; return ok; })) placeRows(previous);
      return;
    }
    previous.forEach(row => row.remove());
    const rows = recent.map(t3Row);
    rows.forEach((row, i) => {
      row.dataset.t3Recent = "true";
      row._fwVersion = versions[i];
    });
    placeRows(rows);
  }
  function t3Render() {
    if (activeFilter !== "t3") return;
    const query = searchInput.value.trim().toLowerCase();
    const scroll = listEl.scrollTop;
    listEl.replaceChildren(t3Button(t3Loading ? "Loading..." : "Refresh T3", () => t3Load(0, true)));
    if (t3Error) listEl.append(t3Error);
    const rank = t => window.FW_PROJECTS_API?.forThread("t3:" + t.id) ? 2 : Number(!!t.pinned);
    for (const thread of window.fwThreadTranscript.nested(t3Page.filter(t => !t.archived).sort((a,b) => rank(b) - rank(a)))) {
      if (query && ![thread.title, thread.project, thread.preview].join(" ").toLowerCase().includes(query)) continue;
      listEl.append(t3Row(thread));
    }
    if (t3Next != null) listEl.append(t3Button("Load older T3 threads", () => t3Load(t3Next)));
    else if (!t3Loading && !t3Error && !t3Page.length) listEl.append("No active T3 threads");
    listEl.scrollTop = scroll;
  }
  async function t3Load(offset = 0, force = false) {
    if (t3Loading) return;
    t3Loading = true;
    t3Error = "";
    t3Render();
    try {
      const page = await t3ListPage(offset, force);
      t3Page = offset ? Array.from(new Map(t3Page.concat(page.threads).map(t => [t.id, t])).values()) : page.threads;
      t3Next = page.next_offset;
      window.__fwT3Threads = bridgeRows();
    } catch (e) {
      t3Error = "T3 unavailable: " + e.message;
      t3Page = [];
      t3Next = null;
    } finally { t3Loading = false; t3Render(); t3Recent(); }
  }
  document.getElementById("t3Handoff").onclick = async () => {
    const source = activeThreadId;
    const dialog = document.createElement("dialog");
    dialog.style.cssText = "width:min(44rem,92vw);background:var(--panel,#17202c);color:inherit;border:1px solid var(--line);border-radius:1rem";
    const title = Object.assign(document.createElement("h3"), { textContent: "Hand off to T3 Code" });
    const log = document.createElement("div");
    log.style.cssText = "max-height:50vh;overflow:auto;white-space:pre-wrap;overflow-wrap:anywhere";
    const note = document.createElement("p");
    note.role = "status";
    const field = document.createElement("select");
    field.style.width = "100%";
    field.setAttribute("aria-label", "Target T3 project");
    const close = t3Button("Close", () => dialog.close());
    const send = t3Button("Start in T3", async () => {
      if (!field.value.trim()) return;
      send.disabled = field.disabled = true;
      note.textContent = "Sending...";
      try {
        await t3Request(T3_THREADS, { project_id: field.value, thread_id: source });
        note.textContent = "Handoff accepted by T3";
        t3Load(); return;
      } catch (e) { note.textContent = "Delivery unconfirmed. Check T3 before retrying. " + e.message; }
      send.disabled = field.disabled = false;
    });
    send.disabled = true;
    dialog.append(close, title, log, note, field, send);
    document.body.append(dialog);
    dialog.showModal();
    dialog.onclose = () => dialog.remove();
    if (!source || !allThreads.some(t => (t.thread_id || t.id) === source && !isMainConsoleThread(t))) {
      note.textContent = "Open a saved Orbis chat first.";
      return;
    }
    log.textContent = "Send the portable conversation history for " + (titleEl.textContent || source) + " to this T3 project.";
    const status = await t3Request(T3_ROOT).catch(() => null);
    if (!status?.t3_projects?.length) { note.textContent = "No available T3 projects"; return; }
    for (const project of status.t3_projects) field.add(new Option(project.title + " / " + project.root, project.id));
    send.disabled = false;
  };
  fwVisibleInterval(() => {
    if (document.hidden) return;
    const chat = typeof currentT3 === "function" ? currentT3() : null;
    // An open T3 conversation is being watched: keep its cadence even without input.
    if (!chat && globalThis.fwBusy?.() === false && Date.now() - t3IdleReadMs < T3_IDLE_REFRESH_MS) return;
    t3IdleReadMs = Date.now();
    if (["all", "t3"].includes(activeFilter) && listEl.offsetParent && !listEl.scrollTop && !searchInput.value) t3Load();
    if (chat) { refreshNativeT3(chat); t3Monitor({ polling: true }); }
    else if (!document.hidden && t3Status.offsetParent) t3Monitor({ polling: true });
  }, T3_REFRESH_MS);
  t3Load();

  let lastThreadMarkup = "";
  const RECENT_CHILD_ROWS = 5;
  const CHILD_PAGE_ROWS = 20;
  let childPage = 0;
  const collapsedChildParents = new Set();
  function drawerThreadRows(threads) {
    // Reserve conversation rows before nesting. Slicing a flattened tree
    // would let one pinned parent's history push running chats off the list.
    const idOf = t => String(t.thread_id || t.id || "");
    const ids = new Set(threads.map(idOf));
    const seen = new Set();
    const roots = [], children = [];
    for (const t of threads) {
      const id = idOf(t);
      if (seen.has(id)) continue;
      seen.add(id);
      if (t.parent_thread_id && (ids.has(t.parent_thread_id) || t.parent_thread_id === MAIN_CONSOLE_ID)) {
        children.push(t);
      } else roots.push(t);
    }
    const delegates = allDelegates.filter(d => d.parent_thread_id &&
      (ids.has(d.parent_thread_id) || d.parent_thread_id === MAIN_CONSOLE_ID));
    const known = new Set(Array.from(seen, bareSubagentId));
    for (const d of mergeSubagents(delegates)) {
      const item = buildDelegateItem(d);
      if (known.has(bareSubagentId(item.id))) continue;
      children.push({ ...item, updated_at_ms: d.updated_at_ms, completed_at: d.completed_at });
    }
    const live = [], recent = [];
    for (const item of children) {
      const time = firstScheduledTimestampMs(item.updated_at_ms, item.updated_at, item.completed_at,
        item.finished_at, item.started_at, item.created_at) || 0;
      const group = idOf(item) === activeThreadId || isRunningStatus(normStatus(item)) ? live : recent;
      group.push({ item, time });
    }
    const newest = (a, b) => b.time - a.time || idOf(a.item).localeCompare(idOf(b.item));
    const rows = roots.slice(0, THREAD_LIST_LIMIT);
    rows.push(...live.sort(newest).slice(0, THREAD_LIST_LIMIT - rows.length).map(r => r.item));
    const size = Math.min(CHILD_PAGE_ROWS, THREAD_LIST_LIMIT - rows.length);
    const pages = size ? Math.ceil(recent.length / size) : 0;
    const expandable = size > RECENT_CHILD_ROWS && recent.length > RECENT_CHILD_ROWS;
    // When space is tight the preview already fills a page. Go directly to
    // older rows instead of offering an expansion that shows the same rows.
    childPage = pages <= 1 && !expandable ? 0 : Math.min(childPage, pages);
    const start = Math.max(0, childPage - 1) * size;
    const count = childPage ? size : Math.min(size, RECENT_CHILD_ROWS);
    rows.push(...recent.sort(newest).slice(start, start + count).map(r => r.item));

    let controls = "";
    if (childPage > 1) controls += '<button type="button" class="mini-btn" data-chat-children-prev>Newer subthreads</button>';
    if (size && start + count < recent.length) {
      const expand = !childPage && expandable;
      const next = expand ? 1 : Math.max(1, childPage) + 1;
      controls += '<button type="button" class="mini-btn" data-chat-children-more="' + next + '">' +
        (expand ? "Show more subthreads (" + recent.length + ")" : "Older subthreads") + '</button>';
    }
    if (childPage && expandable) controls += '<button type="button" class="mini-btn" data-chat-children-less>Show fewer subthreads</button>';
    const nestedRows = window.fwThreadTranscript.nested(rows);
    const childCounts = new Map();
    const rowById = new Map(nestedRows.map(r => [idOf(r), r]));
    for (const r of nestedRows) {
      const pid = r.parent_thread_id ? String(r.parent_thread_id) : "";
      if (pid && rowById.has(pid)) childCounts.set(pid, (childCounts.get(pid) || 0) + 1);
    }
    const isHiddenByCollapsedAncestor = (item) => {
      const visited = new Set();
      let pid = item.parent_thread_id ? String(item.parent_thread_id) : "";
      while (pid && !visited.has(pid)) {
        if (collapsedChildParents.has(pid)) return true;
        visited.add(pid);
        const parent = rowById.get(pid);
        pid = parent && parent.parent_thread_id ? String(parent.parent_thread_id) : "";
      }
      return false;
    };
    const visibleRows = collapsedChildParents.size ? nestedRows.filter(r => !isHiddenByCollapsedAncestor(r)) : nestedRows;
    return { rows: visibleRows, controls, childCounts };
  }
