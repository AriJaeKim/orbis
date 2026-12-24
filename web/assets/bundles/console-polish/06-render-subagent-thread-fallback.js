    function renderSubagentThreadFallback(sub, targetStream) {
      if (!sub || !targetStream) return false;
      const stInfo = classifySubStatus(sub);
      const title = String(sub.title || sub.role || sub.name || sub.summary || sub.id || "Subagent");
      const meta = [sub.provider, sub.model, sub.reasoning_effort || sub.effort].filter(Boolean).join(" · ") || "Subagent";
      if (titleEl) titleEl.textContent = title;
      if (orchTitleEl) orchTitleEl.textContent = title;
      if (srcTagEl) srcTagEl.textContent = meta + " · " + stInfo.label;
      targetStream.innerHTML = "";
      const promptText = String(sub.task || sub.prompt || sub.task_packet?.objective || "").trim();
      if (promptText) {
        const uRow = document.createElement("article");
        uRow.className = "orch-entry";
        uRow.dataset.kind = "user";
        const uHead = document.createElement("strong");
        uHead.textContent = "Task Brief";
        const uBody = document.createElement("div");
        uBody.className = "fw-md";
        if (typeof window.fwRenderRichText === "function") window.fwRenderRichText(uBody, promptText);
        else uBody.textContent = promptText;
        uRow.append(uHead, uBody);
        targetStream.appendChild(uRow);
      }
      const outText = delegatePreview(sub.output || sub.summary || sub.result || sub.text || sub.snippet || sub.error) || ("Status: " + stInfo.label);
      const aRow = document.createElement("article");
      aRow.className = "orch-entry";
      aRow.dataset.kind = "assistant";
      const aHead = document.createElement("strong");
      aHead.textContent = title + " · " + stInfo.label;
      const aBody = document.createElement("div");
      aBody.className = "fw-md";
      if (typeof window.fwRenderRichText === "function") window.fwRenderRichText(aBody, outText);
      else aBody.textContent = outText;
      aRow.dataset.streaming = String(stInfo.bucket === "in_progress");
      aRow.dataset.rawMessage = outText;
      aRow.append(aHead, aBody);
      const parentTid = String(sub.parent_thread_id || "").trim();
      if (parentTid) {
        const openParentBtn = document.createElement("button");
        openParentBtn.type = "button";
        openParentBtn.className = "orch-starter-chip";
        openParentBtn.style.marginTop = "10px";
        openParentBtn.textContent = "Open parent thread →";
        openParentBtn.addEventListener("click", () => loadThread(parentTid));
        aRow.appendChild(openParentBtn);
      }
      targetStream.appendChild(aRow);
      targetStream._fwDelegate = activeThreadId;
      if (classifySubStatus(sub).bucket === "in_progress") reattachWorkingTurn(targetStream, { ...sub, status: "running" });
      targetStream.scrollTop = targetStream.scrollHeight;
      if (typeof window.__fwSyncScrollBottomBtn === "function") window.__fwSyncScrollBottomBtn();
      return true;
    }

    function renderSubsConsoleStream(targetStream) {
      if (!targetStream) return;
      const previous = targetStream.firstElementChild;
      const restoreFocus = previous && previous === document.activeElement;
      const focusedGroup = targetStream.querySelector(".fw-subs-section-head:focus")?.parentElement.dataset.subsGroup;
      const subsList = collectSubagentEntries();
      if (!subsList.length) {
        targetStream.textContent = window.__fwOrchSubagents?.loaded ? "No sub-threads yet."
          : "Sub-thread counts unavailable. " + (window.__fwOrchSubagents?.error || "");
        if (typeof window.__fwSyncScrollBottomBtn === "function") window.__fwSyncScrollBottomBtn();
        return;
      }
      // Compare just the rendered fields. Poll timestamps and unbounded
      // transcripts should neither invalidate nor inflate this snapshot.
      const rows = subsList.map(s => ({
        info: classifySubStatus(s),
        targetTid: String(s.thread_id || s.id || s.delegate_id || s.subagent_id || ""),
        title: String(s.title || s.role || s.name || s.id || "Subagent"),
        meta: [s.provider, s.model, s.reasoning_effort || s.effort].filter(Boolean).join(" · ") || "Subagent",
        preview: subsCardPreview(s)
      }));
      const warning = window.__fwOrchSubagents?.error;
      const snapshot = JSON.stringify([warning, rows]);
      if (subsSnapshots.get(previous) === snapshot) return;
      const content = document.createElement("div");
      const toggle = subThreadToggle(subsList, content, "fw_subthreads_console_collapsed_v1");
      if (warning) toggle.textContent = "Partial sub-thread list: " + warning;
      targetStream.replaceChildren(toggle, content);
      subsSnapshots.set(toggle, snapshot);
      if (restoreFocus) toggle.focus({ preventScroll: true });
      const groups = { in_progress: [], waiting: [], done: [], unknown: [] };
      rows.forEach(row => groups[row.info.bucket].push(row));
      const sections = [
        { key: "in_progress", title: "In Progress", led: "accent", empty: "No subagents in progress." },
        { key: "waiting", title: "To Do", led: "amber", empty: "No subagents to do." },
        { key: "done", title: "Done", led: "ok", empty: "No completed subagents yet." },
        { key: "unknown", title: "Unknown", led: "muted" }
      ];
      sections.forEach((sec) => {
        const entries = groups[sec.key];
        if (!entries.length && sec.key === "unknown") return;
        const secEl = document.createElement("section");
        secEl.className = "fw-subs-section";
        secEl.setAttribute("data-subs-group", sec.key);

        const headEl = document.createElement("button");
        headEl.type = "button";
        headEl.className = "fw-subs-section-head";
        const titleWrap = document.createElement("span");
        titleWrap.className = "fw-subs-section-title";
        const ledEl = document.createElement("span");
        ledEl.className = "led " + sec.led;
        const lblEl = document.createElement("span");
        lblEl.textContent = sec.title;
        titleWrap.append(ledEl, lblEl);

        const countEl = document.createElement("span");
        countEl.className = "tag mono fw-subs-count";
        countEl.textContent = String(entries.length);
        headEl.append(titleWrap, countEl);
        secEl.appendChild(headEl);

        const listWrap = document.createElement("div");
        listWrap.className = "fw-subs-section-list";
        bindSubThreadToggle(headEl, listWrap, SUBS_COLLAPSED_KEY_PREFIX + sec.key);
        if (!entries.length) {
          const emptyNote = document.createElement("div");
          emptyNote.className = "live-empty-note";
          emptyNote.style.padding = "8px 12px";
          emptyNote.textContent = sec.empty;
          listWrap.appendChild(emptyNote);
        } else {
          const buildCard = ({ targetTid, title, meta, preview, info }) => {
            const card = document.createElement("article");
            card.className = "orch-entry fw-subs-card";
            card.dataset.kind = "assistant";
            card.setAttribute("role", "button");
            card.tabIndex = 0;
            if (targetTid) card.setAttribute("data-sub-tid", targetTid);

            const topRow = document.createElement("div");
            topRow.className = "fw-subs-card-head";
            const head = document.createElement("strong");
            head.textContent = title;
            const badge = document.createElement("span");
            badge.className = "tag mono " + info.tone;
            badge.textContent = info.label;
            topRow.append(head, badge);

            const subMeta = document.createElement("div");
            subMeta.className = "fw-subs-card-meta mono";
            subMeta.textContent = meta + (targetTid ? (" · " + targetTid.slice(0, 18)) : "");

            const body = document.createElement("div");
            body.className = "fw-md fw-subs-card-body";
            body.textContent = preview;

            const openHint = document.createElement("div");
            openHint.className = "fw-subs-card-foot mono";
            openHint.textContent = "Open thread →";

            card.append(topRow, subMeta, body, openHint);
            const openSubThread = () => {
              if (targetTid) {
                loadThread(targetTid);
              } else {
                if (typeof window.__fwOpenSubagentInspector === "function") window.__fwOpenSubagentInspector(null);
              }
            };
            card.addEventListener("click", openSubThread);
            card.addEventListener("keydown", (ev) => {
              if (ev.key === "Enter" || ev.key === " ") {
                ev.preventDefault();
                openSubThread();
              }
            });
            return card;
          };
          if (window.fwChatViewport) window.fwChatViewport.paged(listWrap, entries, buildCard, "subs:" + sec.key);
          else entries.forEach(entry => listWrap.appendChild(buildCard(entry)));
        }
        secEl.appendChild(listWrap);
        content.appendChild(secEl);
        if (focusedGroup === sec.key) headEl.focus({ preventScroll: true });
      });
      if (typeof window.__fwSyncScrollBottomBtn === "function") window.__fwSyncScrollBottomBtn();
    }
    const subsSnapshots = new WeakMap();
    window.__fwRefreshSubsConsole = () => {
      const target = isDockedOrch && orchStream ? orchStream : streamEl;
      if (window.fwChatViewport?.defer(target, "subs-console", window.__fwRefreshSubsConsole)) return;
      if (activeThreadId === "subs-console") return renderSubsConsoleStream(target);
      if (!activeThreadId || target?._fwDelegate !== activeThreadId) return;
      const sub = findSubagentById(activeThreadId);
      if (sub && classifySubStatus(sub).bucket === "in_progress") syncRemoteWork({ ...sub, status: "running" });
      else if (sub && target.querySelector(".fw-remote-work")) renderSubagentThreadFallback(sub, target);
    };

  const localThreadsCache = new Map();
  const confirmedThreadSizes = new Map();
  const THREAD_CACHE_BYTES = 8 * 1024 * 1024;
  function budgetConfirmedHistory(tid) {
    const key = String(tid);
    confirmedThreadSizes.delete(key);
    const list = localThreadsCache.get(key);
    if (list) confirmedThreadSizes.set(key, JSON.stringify(list).length * 2);
    let bytes = 0;
    for (const size of confirmedThreadSizes.values()) bytes += size;
    for (const [id, size] of confirmedThreadSizes) {
      if (bytes <= THREAD_CACHE_BYTES && confirmedThreadSizes.size <= 64) break;
      if (id === key || window.__fwWorkingTurns?.has(id)) continue;
      localThreadsCache.delete(id);
      confirmedThreadSizes.delete(id);
      bytes -= size;
    }
  }
  // Daemon notes (role "system", e.g. "Prompt failed: …" or "Prompt stopped.") render as
  // system rows, so they are never mistaken for replies or sent back to the model as history.
  function fwThreadMessageKind(role) {
    const r = String(role || "assistant").toLowerCase();
    return r === "user" ? "user" : r === "system" ? "system" : "assistant";
  }
  // Server state wins. The browser copy is used only when the server holds no turns and the
  // thread was never cleared, or when it extends the server's turns exactly (a reply the daemon
  // is still saving). It never brings back turns the server no longer holds.
  function fwPickThreadMessages(serverMsgs, cachedMsgs, thread) {
    const server = Array.isArray(serverMsgs) ? serverMsgs : [];
    const cached = Array.isArray(cachedMsgs) ? cachedMsgs : [];
    const cleared = Array.isArray(thread?.clear_events) && thread.clear_events.length > 0;
    if (cleared || cached.length <= server.length) return server;
    if (!server.length) return cached;
    const same = (a, b) => String(a?.role || "") === String(b?.role || "")
      && String(a?.content ?? "").trim() === String(b?.content ?? "").trim()
      && JSON.stringify(a?.metadata?.upload_ids) === JSON.stringify(b?.metadata?.upload_ids);
    return server.every((m, i) => same(m, cached[i])) ? cached : server;
  }
  // When the server's turns win (a clear, or a stale browser copy), the browser
  // copy is replaced, so a later failed load cannot bring back pre-clear turns.
  function fwSyncThreadCache(cache, tid, msgs) {
    const key = String(tid);
    if (Array.isArray(msgs) && msgs.length) cache.set(key, msgs.slice(-100));
    else cache.delete(key);
  }
  window.__fwRecordLocalThreadMessage = function recordLocalThreadMessage(tid, role, content, label, ragTrace, metadata) {
    if (!tid || tid === MAIN_CONSOLE_ID || tid === "subs-console") return;
    const key = String(tid);
    const list = localThreadsCache.get(key) || [];
    list.push({
      role: role || "user",
      content: String(content || ""),
      model: metadata?.model || label || "",
      metadata,
      rag_trace: ragTrace || null
    });
    confirmedThreadSizes.delete(key);
    localThreadsCache.set(key, list.slice(-100));
    const thr = (allThreads || []).find((t) => String(t && (t.thread_id || t.id) || "") === key);
    if (thr && content) thr.snippet = String(content).slice(0, 120);
  };
  window.__fwApplyClearedThread = function applyClearedThread(tid, cleared) {
    const thread = cleared && cleared.thread && typeof cleared.thread === "object" ? cleared.thread : cleared;
    const key = String(tid || thread?.id || "");
    if (!key) return;
    const msgs = Array.isArray(thread?.messages) ? thread.messages
      : Array.isArray(cleared?.messages) ? cleared.messages : [];
    fwSyncThreadCache(localThreadsCache, key, msgs);
    budgetConfirmedHistory(key);
    if (key === MAIN_CONSOLE_ID) window.__fwSavedMainConsoleHtml = "";
    if (Array.isArray(thread?.clear_events) && thread.clear_events.length > 0) {
      const lastClear = thread.clear_events[thread.clear_events.length - 1];
      const marker = String(lastClear?.handoff_message_id || lastClear?.cleared_at || thread.clear_events.length);
      (window.__fwThreadClearEpoch = window.__fwThreadClearEpoch || new Map()).set(key, marker);
    }
    const thr = (allThreads || []).find((t) => String(t && (t.thread_id || t.id) || "") === key);
    if (thr) {
      thr.messages = msgs;
      if (Array.isArray(thread?.clear_events)) thr.clear_events = thread.clear_events;
      const lastMsg = msgs.at(-1);
      thr.snippet = lastMsg?.content ? String(lastMsg.content).slice(0, 120) : "";
      thr.preview = thr.snippet;
    }
    if (String(activeThreadId || "") === key) {
      if (typeof loadThread !== "undefined" && loadThread?._abort) {
        try { loadThread._abort.abort("cleared"); } catch (_) {}
        loadThread._abort = null;
      }
      window.chatContext?.select(thread || {});
      renderConversation(key, thread || {}, msgs, [], false, thread?.traces, null, { keepDelegates: true });
      if (key === MAIN_CONSOLE_ID && typeof renderMainConsoleLiveFeed === "function") renderMainConsoleLiveFeed();
    }
  };

