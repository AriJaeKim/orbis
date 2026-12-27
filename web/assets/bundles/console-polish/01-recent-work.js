function fwRecentWork(host, work) {
  const events = [work.messages, work.work_items, work.traceEvents].find(list => Array.isArray(list) && list.length);
  const items = events || [
    { role: "Prompt", content: work.prompt || work.prompt_preview || work.task },
    { role: "Update", content: work.reply || work.summary || work.preview || work.snippet || work.output }
  ];
  const lines = [];
  for (let i = items.length - 1; i >= 0 && lines.length < 5; i--) {
    const m = items[i];
    const value = typeof m === "string" ? m : m?.content || m?.text || m?.detail || m?.summary || m?.title || m?.label;
    if (typeof value !== "string" || !value.trim()) continue;
    const label = String(m.role || m.kind || m.step || "Step").replace(/\s+/g, " ").slice(0, 24);
    const tail = m.kind === "delta";
    const text = (tail ? value.slice(-512) : value.slice(0, 512)).trim().replace(/\s+/g, " ");
    const clipped = tail ? "…" + text.slice(-179) : text.slice(0, 179) + "…";
    lines.unshift(label + " · " + (value.length > 512 || text.length > 180 ? clipped : text));
  }
  let log = host.querySelector(".fw-recent-work");
  if (!lines.length) { log?.remove(); return; }
  if (!log) {
    log = document.createElement("div");
    log.className = "fw-recent-work";
    log.style.cssText = "white-space:pre-line;overflow-wrap:anywhere;font-size:12px;line-height:1.5";
    host.appendChild(log);
  }
  const text = lines.join("\n");
  if (log.textContent !== text) log.textContent = text;
}
(function initFwChatsWorkspace() {
  const sidebar = document.getElementById("fwChatsSidebar");
  const backdrop = document.getElementById("fwChatsBackdrop");
  const toggleBtn = document.getElementById("chatsToggleSidebarBtn");
  const closeBtn = document.getElementById("chatsCloseSidebarBtn");
  const searchInput = document.getElementById("chatsRagSearchInput");
  const filterWrap = document.getElementById("chatsFilterChips");
  const schedSortBar = document.getElementById("chatsScheduledSortBar");
  const schedSortSelect = document.getElementById("chatsScheduledSortSelect");
  const listEl = document.getElementById("chatsThreadList");
  const mainConsoleBtn = document.getElementById("chatsMainConsoleBtn");
  const streamEl = document.getElementById("chatsMessageStream");
  const titleEl = document.getElementById("chatsActiveTitle");
  const srcTagEl = document.getElementById("chatsActiveSourceTag");
  const newBtn = document.getElementById("chatsNewThreadBtn");
  const clearBtn = document.getElementById("chatsClearBtn");
  const inspBtn = document.getElementById("chatsOpenInspectorBtn");
  const floatPill = document.getElementById("chatsFloatingPill");
  const floatText = document.getElementById("chatsFloatingPillText");
  if (!listEl || !streamEl || !mainConsoleBtn || !sidebar) return;
  const mainConsoleStar = mainConsoleBtn.querySelector(".tag");

  let allThreads = [];
  let allDelegates = [];
  let delegatesLoadedOnce = false;
  let activeFilter = "all";
  let activeSidebarTab = "threads";
  let activeThreadId = null;
  let searchTimer = null;
  const MAIN_CONSOLE_ID = "main-console";
  const MAIN_CONSOLE_TITLE = "Main Console";
  let mainConsoleDefaultApplied = false;
  function setActiveChatThread(tid) {
    activeThreadId = window.__fwActiveChatThreadId = tid;
    window.fwHost?.header(tid);
    const isMain = tid === MAIN_CONSOLE_ID;
    mainConsoleBtn.classList.toggle("is-active", isMain);
    if (isMain) mainConsoleBtn.setAttribute("aria-current", "page");
    else mainConsoleBtn.removeAttribute("aria-current");
    // Drives the Main Console reading styles (the button lives inside the sidebar).
    mainConsoleBtn.closest?.("#fwChatsSidebar")?.classList.toggle("fw-main-console", isMain);
    try {
      window.dispatchEvent(new CustomEvent("fw:active-thread-changed", {
        detail: { threadKey: String(tid || "") }
      }));
    } catch (_) {}
  }

  function previousChat() {
    // A second click during a load must still return to the last settled conversation.
    if (loadThread._abort?.restore) return loadThread._abort.restore;
    const id = activeThreadId, chat = typeof nativeT3 === "undefined" ? null : nativeT3;
    const stream = isDockedOrch && orchStream ? orchStream : streamEl;
    const nodes = Array.from(stream?.childNodes || stream?.children || [])
      .filter(node => !node.classList?.contains("fw-thread-load-error"));
    const headers = [titleEl, orchTitleEl, srcTagEl].map(el => el?.textContent);
    const { scrollTop, _fwDelegate, _fwViewTid, _fwWindow, _fwPinned } = stream || {};
    return (tid, ctrl, error) => {
      if (activeThreadId !== tid || (ctrl && loadThread._abort !== ctrl)) return false;
      clearThreadLoad();
      if (chat) {
        const next = loadThread._abort = typeof AbortController === "function" ? new AbortController() : null;
        chat.signal = next?.signal;
        nativeT3 = chat;
      }
      setActiveChatThread(id);
      const previous = allThreads.find(t => (t.thread_id || t.id) === id);
      window.chatContext?.select(previous);
      window.__fwSyncComposerButtons?.();
      [titleEl, orchTitleEl, srcTagEl].forEach((el, i) => { if (el) el.textContent = headers[i]; });
      stream?.replaceChildren?.(...nodes);
      if (stream) Object.assign(stream, { scrollTop, _fwDelegate, _fwViewTid, _fwWindow, _fwPinned });
      if (error) stream?.prepend?.(error);
      else window.showToast?.("Could not open the conversation. Try again.");
      renderThreadList(allThreads);
      return false;
    };
  }

  function clearThreadLoad(capture = false) {
    const prevAbort = (typeof loadThread !== 'undefined' && loadThread) ? loadThread._abort : null;
    const restore = capture ? previousChat() : (prevAbort?.restore || null);
    nativeT3 = null;
    if (prevAbort) {
      try { prevAbort.abort("superseded"); } catch (_) {}
      loadThread._abort = null;
    }
    const target = (isDockedOrch && orchStream) ? orchStream : streamEl;
    if (target) target._fwDelegate = null;
    return restore;
  }

  mainConsoleBtn.addEventListener("click", () => loadThread(MAIN_CONSOLE_ID));

  function isMainConsoleThread(t) {
    if (!t) return false;
    return String(t.thread_id || t.id || "") === MAIN_CONSOLE_ID || t.role === "main" || t.is_main === true;
  }
  // Keep the permanent Main Console record available even before it has messages.
  function withMainConsole(list) {
    const rest = (Array.isArray(list) ? list : []).filter((t) => !isMainConsoleThread(t));
    const found = (Array.isArray(list) ? list : []).find((t) => isMainConsoleThread(t));
    const main = Object.assign(
      { id: MAIN_CONSOLE_ID, thread_id: MAIN_CONSOLE_ID, title: MAIN_CONSOLE_TITLE, role: "main", status: "idle", messages: [] },
      found || {},
      { title: MAIN_CONSOLE_TITLE }
    );
    mainConsoleStar.hidden = !main.starred;
    return [main].concat(rest);
  }

  const LONG_PRESS_MS = 450;
  const LONG_PRESS_MOVE_THRESHOLD_PX = 10;
  const THREAD_TITLE_MAX_BYTES = 256;
  const THREAD_LIST_PAGE = 60, THREAD_LIST_MAX = 250; // the daemon's page cap
  let THREAD_LIST_LIMIT = THREAD_LIST_PAGE; // grows by a page with "Load more threads"
  const threadActionDialog = document.createElement("dialog");
  threadActionDialog.className = "fw-thread-actions-dialog";
  threadActionDialog.setAttribute("aria-label", "Thread actions");
  document.body.appendChild(threadActionDialog);
  let actionAnchor = null;
  let threadActionBusy = false;
  let archivedThreads = [];
  const renderedThreads = new Map();

  function threadActionRow(event) {
    return event.target instanceof Element ? event.target.closest("[data-chat-tid]") : null;
  }

  const THREAD_BLURB_MARGIN_PX = 12;
  const THREAD_BLURB_OFFSET_PX = 6;
  function positionThreadActionBlurb(row, coords) {
    if (window.innerWidth <= 600) {
      threadActionDialog.style.left = "";
      threadActionDialog.style.top = "";
      return;
    }
    const rowRect = row.getBoundingClientRect();
    const anchorX = coords && Number.isFinite(coords.x) ? coords.x + THREAD_BLURB_OFFSET_PX : rowRect.right + THREAD_BLURB_OFFSET_PX;
    const anchorY = coords && Number.isFinite(coords.y) ? coords.y + THREAD_BLURB_OFFSET_PX : rowRect.top;
    const dlgRect = threadActionDialog.getBoundingClientRect();
    const w = dlgRect.width || 248;
    const h = dlgRect.height || 260;
    const maxLeft = Math.max(THREAD_BLURB_MARGIN_PX, window.innerWidth - w - THREAD_BLURB_MARGIN_PX);
    const maxTop = Math.max(THREAD_BLURB_MARGIN_PX, window.innerHeight - h - THREAD_BLURB_MARGIN_PX);
    const left = Math.max(THREAD_BLURB_MARGIN_PX, Math.min(anchorX, maxLeft));
    const top = Math.max(THREAD_BLURB_MARGIN_PX, Math.min(anchorY, maxTop));
    threadActionDialog.style.left = left + "px";
    threadActionDialog.style.top = top + "px";
    threadActionDialog.style.setProperty("--fw-blurb-origin-x", anchorX > maxLeft ? "100%" : "0%");
    threadActionDialog.style.setProperty("--fw-blurb-origin-y", anchorY > maxTop ? "100%" : "0%");
  }

  function openThreadActions(row, coords) {
    let item = row._fwThreadAction || renderedThreads.get(row.dataset.chatTid);
    if (row === mainConsoleBtn) {
      const thread = allThreads.find(isMainConsoleThread);
      item = {
        id: MAIN_CONSOLE_ID, title: MAIN_CONSOLE_TITLE, thread,
        persisted: Boolean(thread), pinned: thread?.pinned, starred: thread?.starred
      };
    }
    if (!item || !row.isConnected || threadActionDialog.open) return;
    actionAnchor = row;
    showThreadActionStep(item, "actions");
    threadActionDialog.showModal();
    positionThreadActionBlurb(row, coords);
  }

  function showThreadActionStep(item, step) {
    const sheet = document.createElement("div");
    sheet.className = "fw-thread-actions-sheet";
    const heading = document.createElement("h3");
    heading.textContent = item.title;
    sheet.appendChild(heading);
    const buttons = document.createElement("div");
    buttons.className = "fw-thread-actions-buttons";
    sheet.appendChild(buttons);
    const error = document.createElement("p");
    error.setAttribute("role", "alert");
    error.hidden = true;
    sheet.appendChild(error);
    threadActionDialog.replaceChildren(sheet);
    function fail(message) {
      error.textContent = message;
      error.hidden = false;
    }
    function button(label, action, danger) {
      const el = document.createElement("button");
      el.type = "button";
      el.textContent = label;
      if (danger) el.className = "fw-thread-action-delete";
      el.addEventListener("click", action);
      buttons.appendChild(el);
      return el;
    }
    async function run(action) {
      if (threadActionBusy) return;
      threadActionBusy = true;
      const controls = sheet.querySelectorAll("button, input, textarea");
      controls.forEach((el) => { el.disabled = true; });
      error.hidden = true;
      try {
        await action();
        threadActionDialog.close();
      } catch (failure) {
        fail(failure.message || "Unable to update this thread.");
      } finally {
        threadActionBusy = false;
        controls.forEach((el) => { el.disabled = false; });
      }
    }
    if (step === "import") {
      heading.textContent = "Import Handoff";
      const input = document.createElement("textarea");
      input.rows = 5;
      input.style.cssText = "width:100%;box-sizing:border-box;resize:vertical";
      input.placeholder = "Paste a handoff packet to start a new thread";
      input.setAttribute("aria-label", "Handoff JSON");
      input.spellcheck = false;
      buttons.appendChild(input);
      button("Start new thread", () => run(async () => {
        const body = input.value.trim();
        if (!body || new TextEncoder().encode(body).length > 64000) throw new Error("Paste a packet of up to 64 KB.");
        const response = await fetch("/v1/threads/import-handoff", {
          method: "POST", credentials: "same-origin", headers: { "Content-Type": "application/json" }, body
        });
        if (!response.ok) throw new Error("Could not import this packet. Check its format and size.");
        fwPanelReadsInvalidate();
        const { thread } = await response.json();
        allThreads = withMainConsole([{ ...thread, persisted: true, source: "Native" }, ...allThreads]);
        window.__fwAllThreads = allThreads;
        await loadThread(thread.id);
        if (typeof window.showToast === "function") window.showToast("Handoff imported into a new thread");
      }));
      button("Cancel", () => showThreadActionStep(item, "actions"));
      input.focus();
    } else if (step === "rename") {
      const input = document.createElement("input");
      input.type = "text";
      input.value = item.title;
      input.setAttribute("aria-label", "Thread title");
      buttons.appendChild(input);
      const save = () => {
        const title = input.value.trim();
        if (!title || new TextEncoder().encode(title).length > THREAD_TITLE_MAX_BYTES) {
          fail("Enter a title of up to " + THREAD_TITLE_MAX_BYTES + " bytes.");
          return;
        }
        run(() => updateThreadAction(item.id, { title }));
      };
      input.addEventListener("keydown", (event) => {
        if (event.key === "Enter") { event.preventDefault(); save(); }
      });
      button("Save", save);
      button("Cancel", () => showThreadActionStep(item, "actions"));
      input.focus();
      input.select();
    } else if (step === "delete") {
      const prompt = document.createElement("p");
      prompt.textContent = "Permanently delete this thread and its messages?";
      buttons.appendChild(prompt);
      const cancel = button("Cancel", () => showThreadActionStep(item, "actions"));
      button("Delete permanently", () => run(() => updateThreadAction(item.id, null)), true);
      cancel.focus();
    } else {
      if (item.persisted) {
        button("Rename", () => showThreadActionStep(item, "rename"));
        button(item.pinned ? "Unpin" : "Pin", () => run(() => updateThreadAction(item.id, { pinned: !item.pinned })));
        button(item.starred ? "Unstar" : "Star", () => run(() => updateThreadAction(item.id, { starred: !item.starred })));
        if (item.id !== MAIN_CONSOLE_ID) button(item.archived ? "Unarchive" : "Archive", () => run(() => updateThreadAction(item.id, { archived: !item.archived })));
      }
      if (item.persisted && item.id !== MAIN_CONSOLE_ID) {
        const api = window.FW_PROJECTS_API;
        const owner = api?.forThread(item.id);
        if (owner) button("Clear Project Orchestrator", () => run(() => api.appoint(owner, null)));
        else if (!item.archived && api) {
          const select = document.createElement("select");
          select.setAttribute("aria-label", "Project");
          for (const p of api.list().filter(p => !p.archived)) select.add(new Option(p.name, p.id));
          if (select.options.length) {
            buttons.appendChild(select);
            button("Appoint as Project Orchestrator", () => run(() => api.appoint(api.list().find(p => p.id === select.value), item.id)));
          }
        }
      }
      if (item.persisted && !item.id.startsWith("t3:")) button("Export Handoff", () => run(async () => {
        const response = await fetch("/v1/threads/" + encodeURIComponent(item.id) + "/handoff", {
          method: "POST", credentials: "same-origin", headers: { "Content-Type": "application/json" }, body: "{}"
        });
        if (!response.ok) throw new Error("Could not export this thread. Check that it has shareable messages.");
        const wire = await response.text();
        const packet = JSON.parse(wire);
        try { await navigator.clipboard.writeText(wire); }
        catch (_) { throw new Error("Clipboard access failed. Allow copying and try again."); }
        const usage = packet.token_estimate.toLocaleString() + " / 16,000 estimated tokens · " +
          (packet.byte_len / 1000).toFixed(1) + " / 64 KB";
        if (typeof window.showToast === "function") window.showToast("Handoff copied · " + usage + (packet.truncated ? " · Shortened" : ""));
      }));
      button("Notifications & Bubbles", () => {
        const settings = window.fwReplySettings;
        settings.openChat(item.id, item.title, settings.projectFor(item.id, item.thread));
      });
      button("Import Handoff", () => showThreadActionStep(item, "import"));
      button("Copy Thread ID", () => run(async () => {
        try { await navigator.clipboard.writeText(item.id); }
        catch (_) { throw new Error("Could not copy the thread ID."); }
        if (typeof window.showToast === "function") window.showToast("Thread ID copied");
      }));
      if (item.persisted && !item.running && item.id !== MAIN_CONSOLE_ID) button("Delete", () => showThreadActionStep(item, "delete"), true);
      button("Close", () => threadActionDialog.close());
      if (threadActionDialog.open) buttons.querySelector("button").focus();
    }
  }

  async function updateThreadAction(id, patch) {
    const deleting = patch === null;
    if (id === MAIN_CONSOLE_ID && (deleting || (patch && patch.archived === true))) {
      throw new Error("The Main Console is permanent and cannot be deleted or archived.");
    }
    const resp = await fetch("/v1/threads/" + encodeURIComponent(id), {
      method: deleting ? "DELETE" : "PATCH",
      credentials: "same-origin",
      headers: deleting ? undefined : { "Content-Type": "application/json" },
      body: deleting ? undefined : JSON.stringify(patch)
    });
    if (resp.status === 405) throw new Error("Install the Fleet Watch daemon update to edit threads.");
    if (resp.status === 409) throw new Error("This thread has active work and cannot be deleted.");
    if (!resp.ok) {
      const data = await resp.json().catch(() => null);
      const detail = [data?.error?.message, data?.message, data?.error, data?.error?.code, data?.code]
        .find(value => typeof value === "string" && value.trim())?.trim().slice(0, 240);
      throw new Error("Could not update the thread (HTTP " + resp.status + ")." + (detail ? " " + detail : ""));
    }
    const result = await resp.json();
    if (deleting ? result.ok !== true : !result.thread || result.thread.id !== id) {
      throw new Error("The daemon returned an invalid thread update.");
    }
    if (id.startsWith("t3:")) {
      const revise = rows => rows.flatMap(t => "t3:" + t.id !== id ? [t] : deleting ? [] : [{ ...t, ...result.thread, id: t.id }]);
      t3Page = revise(t3Page);
      t3Snapshot = revise(t3Snapshot);
      if (deleting) {
        forgetT3Transcript(id.slice(3));
        await window.FW_PROJECTS_API?.sync();
      } else if (result.thread.title) {
        const key = id.slice(3);
        const cached = t3Transcripts.get(key);
        if (cached) cached.title = result.thread.title;
        if (currentT3()?.id === key) currentT3().thread.title = result.thread.title;
      }
      window.__fwT3Threads = bridgeRows();
      t3Render();
    }
    if (deleting && !id.startsWith("t3:")) window.FW_PROJECTS_API?.sync();
    threadPolls.clear();
    const matches = (thread) => String(thread.thread_id || thread.id || "") === id;
    const existing = allThreads.find(matches) || archivedThreads.find(matches);
    allThreads = allThreads.filter((thread) => !matches(thread));
    archivedThreads = archivedThreads.filter((thread) => !matches(thread));
    if (!deleting && existing) {
      const updated = Object.assign({}, existing, result.thread);
      (updated.archived ? archivedThreads : allThreads).unshift(updated);
      if (id === MAIN_CONSOLE_ID) mainConsoleStar.hidden = !updated.starred;
    }
    window.__fwAllThreads = allThreads;
    if (activeThreadId === id) {
      if (deleting) {
        activeThreadId = null;
        if (window.__fwActiveChatThreadId === id) window.__fwActiveChatThreadId = null;
        window.chatContext?.select();
        if (titleEl) titleEl.textContent = MAIN_CONSOLE_TITLE;
        if (orchTitleEl) orchTitleEl.textContent = MAIN_CONSOLE_TITLE;
        streamEl.replaceChildren();
        if (isDockedOrch && orchStream) orchStream.replaceChildren();
        window.setTimeout(() => loadThread(MAIN_CONSOLE_ID), 0);
      } else if (result.thread.archived) {
        window.setTimeout(() => loadThread(MAIN_CONSOLE_ID), 0);
      } else {
        if (titleEl) titleEl.textContent = result.thread.title;
        if (orchTitleEl) orchTitleEl.textContent = result.thread.title;
      }
    }
    renderThreadList(allThreads, false);
    void fetchThreads(true);
  }

  async function runScheduleNow(id) {
    if (!id) return;
    await window.__fwRunNativeSchedule(id, id);
    fetchSchedulesForChats(true);
  }
  const pendingThreadPress = window.__fwCreatePressHold({
    holdMs: LONG_PRESS_MS, slopPx: LONG_PRESS_MOVE_THRESHOLD_PX, findKey: () => null,
    find(target, event) {
      const row = target.closest?.("#chatsMainConsoleBtn, #chatsThreadList [data-chat-tid], #fwW4Sched [data-run-schedule]");
      if (!row || (!row.matches("button") && target.closest("button"))) return null;
      return row.dataset.runSchedule || ["touch", "pen"].includes(event.pointerType) ? row : null;
    },
    onHold(row, { event }) {
      if (!row.isConnected) return;
      if (row.dataset.runSchedule) return runScheduleNow(row.dataset.runSchedule);
      openThreadActions(row, { x: event.clientX, y: event.clientY });
    }
  });
  sidebar.addEventListener("contextmenu", event => {
    const row = threadActionRow(event);
    if (!row) return;
    event.preventDefault();
    if (event.button === 2 && !["touch", "pen"].includes(event.pointerType)) openThreadActions(row, { x: event.clientX, y: event.clientY });
  });
  sidebar.addEventListener("keydown", event => {
    if (event.key !== "ContextMenu" && !(event.shiftKey && event.key === "F10")) return;
    const row = threadActionRow(event);
    if (row) { event.preventDefault(); openThreadActions(row); }
  });
  threadActionDialog.addEventListener("click", (event) => {
    if (event.target === threadActionDialog && !threadActionBusy) threadActionDialog.close();
  });
  threadActionDialog.addEventListener("cancel", (event) => {
    if (threadActionBusy) event.preventDefault();
  });
  threadActionDialog.addEventListener("close", () => {
    if (actionAnchor && actionAnchor.isConnected) actionAnchor.focus();
  });

  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function setDrawerOpen(open) {
    const toggle = open ? window.__fwOpenLeftDrawer : window.__fwCloseLeftDrawer;
    if (toggle) return toggle();
    if (sidebar) sidebar.classList.toggle("is-open", !!open);
    if (backdrop) backdrop.hidden = !open;
  }

  if (toggleBtn) toggleBtn.addEventListener("click", () => setDrawerOpen(true));
  if (closeBtn) closeBtn.addEventListener("click", () => setDrawerOpen(false));
  if (backdrop) backdrop.addEventListener("click", () => setDrawerOpen(false));

  function openInspector() {
    if (window.fwOpenThreadOutput) return window.fwOpenThreadOutput();
    const dlg = document.getElementById("fwThreadInspectorDialog");
    if (dlg && typeof dlg.showModal === "function") {
      if (!dlg.open) dlg.showModal();
      const trigger = document.getElementById("openThreadInspectorBtn");
      if (trigger) trigger.click();
    }
  }
  if (inspBtn) inspBtn.addEventListener("click", openInspector);
  if (floatPill) floatPill.addEventListener("click", openInspector);

  // Wire Monitor sub-tabs (Usage & Compute / Devices / Queues & Pipeline)
  document.querySelectorAll("[data-monitor-sub]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const sub = btn.getAttribute("data-monitor-sub");
      if (sub && typeof window.switchMonitorSub === "function") window.switchMonitorSub(sub);
    });
  });

  // Dock Full Chat (#orchPage) into main Chats pane with Gemini design language & all Full Chat options
  const chatsMain = document.querySelector("#tab-overview .fw-chats-main");
