  async function loadDetail(threadId, opts) {
    stopAgentClock();
    const request = ++detailLoadSequence;
    const fallback = agents.find((agent) => agent.thread_id === threadId);
    const wasDetail = Boolean(currentDetailId);
    currentDetailId = threadId;
    if (!wasDetail && !(opts && opts.skipHistory)) {
      pushMenuHistory("thread-detail");
    }
    if (filterBar) filterBar.style.display = "none";
    body.replaceChildren();
    const loading = document.createElement("div");
    loading.className = "live-empty-note";
    loading.textContent = "Loading thread conversation & output…";
    body.appendChild(loading);
    try {
      let data = await readActivityThread(threadId, fallback);
      if (request !== detailLoadSequence || !dlg.open) return;
      if (fallback && (!data || !data.ok)) {
        data = Object.assign({}, fallback, { ok: true, messages: [] });
      }
      body.replaceChildren();
      if (!data || !data.ok) {
        const err = document.createElement("div");
        err.className = "live-empty-note";
        err.textContent = "Could not load thread conversation (" + ((data && data.error) || "unavailable") + ").";
        body.appendChild(err);
        return;
      }
      const th = Object.assign({}, fallback, data);
      th.summary = redactAgentPreview(data.summary || (fallback && fallback.summary));
      th.parent_thread_id = data.parent_thread_id || (fallback && fallback.parent_thread_id);
      const bar = document.createElement("div");
      bar.className = "fw-ti-detail-bar";
      bar.style.cssText = "display:flex;align-items:center;gap:6px;flex-wrap:wrap;justify-content:space-between;";
      const barLeft = document.createElement("div");
      barLeft.style.cssText = "display:flex;align-items:center;gap:6px;flex-wrap:wrap;";
      const backBtn = document.createElement("button");
      backBtn.type = "button";
      backBtn.className = "mini-btn";
      backBtn.textContent = "← All agents";
      backBtn.addEventListener("click", () => {
        if (history.state && history.state.fwMenuKind === "thread-detail") history.back();
        else renderTree();
      });
      barLeft.appendChild(backBtn);
      if (th.parent_thread_id) {
        const parBtn = document.createElement("button");
        parBtn.type = "button";
        parBtn.className = "mini-btn";
        parBtn.textContent = "↑ Parent";
        parBtn.addEventListener("click", () => loadDetail(th.parent_thread_id));
        barLeft.appendChild(parBtn);
      }
      const barRight = document.createElement("div");
      barRight.style.cssText = "display:flex;align-items:center;gap:6px;";
      const refBtn = document.createElement("button");
      refBtn.type = "button";
      refBtn.className = "mini-btn";
      refBtn.id = "fwTiDetailRefreshBtn";
      refBtn.textContent = "↻ Refresh";
      refBtn.addEventListener("click", () => loadDetail(th.thread_id || threadId));
      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "mini-btn";
      copyBtn.id = "fwTiDetailCopyBtn";
      copyBtn.textContent = "Copy";
      copyBtn.addEventListener("click", async () => {
        const lines = [
          "# " + (th.title || th.thread_id),
          "Status: " + (th.status || "unknown") + (th.provider ? " · " + th.provider : "") + (th.model ? " · " + th.model : ""),
          ""
        ];
        (th.messages || []).forEach((m) => {
          lines.push("[" + String(m.role || "assistant").toUpperCase() + (m.time ? " " + m.time : "") + "]");
          lines.push(String(m.content || ""));
          lines.push("");
        });
        try {
          await navigator.clipboard.writeText(lines.join("\n"));
          copyBtn.textContent = "Copied ✓";
          setTimeout(() => { copyBtn.textContent = "Copy"; }, 1600);
        } catch (_) {
          copyBtn.textContent = "Copy failed";
          setTimeout(() => { copyBtn.textContent = "Copy"; }, 1600);
        }
      });
      const openFullBtn = document.createElement("button");
      openFullBtn.type = "button";
      openFullBtn.className = "fw-ti-open-full-btn";
      openFullBtn.id = "fwTiOpenFullChatBtn";
      openFullBtn.textContent = "Open in Full Chat";
      openFullBtn.addEventListener("click", () => openThreadInFullChat(th));
      barRight.append(openFullBtn, refBtn, copyBtn);
      bar.append(barLeft, barRight);
      body.appendChild(bar);

      const headerCard = document.createElement("div");
      headerCard.className = "fw-ti-node";
      headerCard.id = "fwThreadOutputView";
      const hTitle = document.createElement("div");
      hTitle.style.cssText = "font:700 14px/1.3 var(--font-sans);";
      hTitle.textContent = th.title || th.thread_id;
      const hMeta = document.createElement("div");
      hMeta.className = "fw-ti-node-meta";
      [
        th.status || "unknown",
        th.provider || "unknown",
        th.model || "",
        fmtTime(th.started_at) ? ("started " + fmtTime(th.started_at)) : "",
        fmtTime(th.completed_at) ? ("done " + fmtTime(th.completed_at)) : ""
      ].filter(Boolean).forEach((txt) => {
        const tag = document.createElement("span");
        tag.className = "tag mono";
        tag.textContent = txt;
        hMeta.appendChild(tag);
      });
      headerCard.append(hTitle, hMeta);
      body.appendChild(headerCard);

      const msgs = Array.isArray(th.messages) ? th.messages : [];
      const sortKey = "fw_thread_msg_sort_v1";
      let sortOrder = (localStorage.getItem(sortKey) === "oldest") ? "oldest" : "newest";
      const convHead = document.createElement("div");
      convHead.style.cssText = "display:flex;align-items:center;justify-content:space-between;gap:8px;margin-top:8px;";
      const convLbl = document.createElement("div");
      convLbl.className = "fw-ti-section-label";
      convLbl.style.margin = "0";
      convLbl.textContent = "Thread Conversation & Output (" + msgs.length + " turn" + (msgs.length === 1 ? "" : "s") + ", redacted)";
      const sortBtn = document.createElement("button");
      sortBtn.type = "button";
      sortBtn.className = "mini-btn";
      sortBtn.id = "fwThreadSortBtn";
      sortBtn.textContent = sortOrder === "newest" ? "↓ Newest first" : "↑ Oldest first";
      convHead.append(convLbl, sortBtn);
      body.appendChild(convHead);

      if (msgs.length) {
        const convList = document.createElement("div");
        convList.className = "fw-ti-conv-list";
        convList.id = "fwThreadOutputMessages";
        convList.style.cssText = "display:flex;flex-direction:column;gap:8px;";
        const renderMsgs = () => {
          convList.replaceChildren();
          const ordered = sortOrder === "newest" ? msgs.slice().reverse() : msgs;
          ordered.forEach((m) => {
            const role = String(m.role || "assistant").toLowerCase();
            const mc = document.createElement("div");
            mc.className = "fw-ti-msg fw-ti-turn is-" + role;
            const mh = document.createElement("div");
            mh.className = "fw-ti-msg-head";
            const r = document.createElement("span");
            r.textContent = role.toUpperCase();
            r.style.fontWeight = "700";
            const ts = document.createElement("span");
            ts.textContent = fmtTime(m.time || m.created_at);
            mh.append(r, ts);
            const mb = document.createElement("div");
            mb.className = "fw-md";
            const txt = String(m.content || m.text || "");
            if (typeof window.fwRenderRichText === "function") window.fwRenderRichText(mb, txt);
            else mb.textContent = txt;
            mc.append(mh, mb);
            convList.appendChild(mc);
          });
        };
        sortBtn.addEventListener("click", () => {
          sortOrder = sortOrder === "newest" ? "oldest" : "newest";
          try { localStorage.setItem(sortKey, sortOrder); } catch (_) {}
          sortBtn.textContent = sortOrder === "newest" ? "↓ Newest first" : "↑ Oldest first";
          renderMsgs();
        });
        renderMsgs();
        body.appendChild(convList);
      } else {
        const empty = document.createElement("div");
        empty.className = "live-empty-note";
        empty.textContent = "No conversation output recorded yet for this thread.";
        body.appendChild(empty);
      }
      if (th.children && th.children.length) {
        const subList = document.createElement("div");
        subList.className = "fw-ti-sub-list";
        th.children.forEach((k) => subList.appendChild(renderSubNode(k, 1)));
        body.append(subThreadToggle(th.children, subList, "fw_subagents_minimized_v1"), subList);
      }
    } catch (e) {
      if (request !== detailLoadSequence || !dlg.open) return;
      body.replaceChildren();
      const err = document.createElement("div");
      err.className = "live-empty-note";
      err.textContent = "Network error loading thread conversation.";
      body.appendChild(err);
    }
  }
  window.fwOpenThreadOutput = function (threadId) {
    if (!dlg.open) dlg.showModal();
    if (threadId) loadDetail(threadId);
    else loadThreads();
  };

  let inspectorVersion;
  // Shared by the inspector and the strip, so both join one read.
  const DELEGATE_LIST_URL = "/v1/delegates?limit=" + 100;
  async function loadThreads() {
    const request = ++threadLoadSequence;
    if (meta) meta.textContent = "Refreshing…";
    if (!body.firstChild) body.textContent = "Loading threads…";
    try {
      const [threadsRead, delegatesRead] = await Promise.allSettled([
        fwPanelRead("/v1/threads?limit=40"), fwPanelRead(DELEGATE_LIST_URL)
      ]);
      if (request !== threadLoadSequence || !dlg.open) return;
      const data = threadsRead.value?.data || {};
      const delData = delegatesRead.value?.data;
      if (!Array.isArray(data.threads) && !Array.isArray(delData?.delegates)) {
        if (meta) meta.textContent = "Unavailable";
        if (!body.firstElementChild) body.textContent = "Threads unavailable.";
        return;
      }
      const delegates = Array.isArray(delData?.delegates) ? delData.delegates : [];
      const subCount = Number(data.subagent_count || 0) || delegates.length;
      if (meta) meta.textContent = (data.threads || []).length + " threads · " + subCount + " subagents";
      const tag = threadsRead.value?.tag;
      const version = tag && JSON.stringify([tag, delegatesRead.value?.tag || delegates]);
      if (version && version === inspectorVersion && !currentDetailId && body.querySelector(".fw-agent-list")) return;
      const byParent = new Map();
      for (const d of delegates) {
        const parent = d.parent_thread_id || d.thread_id;
        if (!byParent.has(parent)) byParent.set(parent, []);
        byParent.get(parent).push(d);
      }
      const listed = data.threads || [];
      currentThreads = (globalThis.fwThreadPages?.attach(listed) ?? listed).map((thread) => {
        const id = thread.thread_id || thread.id;
        const children = new Map((thread.children || []).map((child) => [child.thread_id || child.id, child]));
        (byParent.get(id) || []).forEach((d) => {
          children.set(d.id, Object.assign({}, children.get(d.id), d, {
            thread_id: d.id,
            title: deriveDelegateTitle(d, children.get(d.id)),
            status: agentStatus(d)
          }));
        });
        return Object.assign({}, thread, { thread_id: id, children: Array.from(children.values()) });
      });
      agents = collectAgentRows(currentThreads, delegates);
      if (currentDetailId) loadDetail(currentDetailId, { skipHistory: true });
      else {
        renderTree();
        inspectorVersion = version;
      }
    } catch (_) {
      if (request === threadLoadSequence && meta) meta.textContent = "Offline";
    }
  }

  dlg.addEventListener("close", () => {
    inspectorVersion = null;
    threadLoadSequence += 1;
    if (currentDetailId) body.replaceChildren();
    stopAgentClock();
    detailLoadSequence += 1;
    currentDetailId = null;
  });

  function openInspector() {
    if (!dlg.open) dlg.showModal();
    loadThreads();
  }

  if (openBtn) openBtn.addEventListener("click", (e) => { e.stopPropagation(); openInspector(); });
  if (closeBtn) closeBtn.addEventListener("click", () => { dlg.close(); popMenuHistoryIfNeeded(); });
  if (refreshBtn) refreshBtn.addEventListener("click", loadThreads);
  dlg.addEventListener("click", (e) => { if (e.target === dlg) { dlg.close(); popMenuHistoryIfNeeded(); } });
  dlg.addEventListener("cancel", (e) => {
    if (currentDetailId) {
      e.preventDefault();
      renderTree();
      popMenuHistoryIfNeeded();
    }
  });
  document.querySelectorAll("[data-ti-filter]").forEach((btn) => {
    btn.addEventListener("click", () => {
      currentFilter = btn.getAttribute("data-ti-filter") || "all";
      document.querySelectorAll("[data-ti-filter]").forEach((b) => b.classList.toggle("is-active", b === btn));
      renderTree();
    });
  });

  // Also make clicking Active Agents & Sessions list open the inspector
  const agentsList = document.getElementById("dfhAgentsList");
  if (agentsList) {
    agentsList.style.cursor = "pointer";
    agentsList.title = "Click to inspect ephemeral threads & subagents";
    agentsList.addEventListener("click", openInspector);
  }

  // Wire T3-style Full-Chat header inspector button, floating pill & embedded subagent cards
  const orchInspBtn = document.getElementById("orchOpenInspectorBtn");
  const orchFloatPill = document.getElementById("orchFloatingPill");
  const orchSubStrip = document.getElementById("orchSubagentStrip");
  const orchThreadsBlock = document.getElementById("orchThreadsBlock");
  const orchThreadsCount = document.getElementById("orchThreadsCount");
  const orchThreadsMinBtn = document.getElementById("orchThreadsMinBtn");
  const orchThreadsMinPill = document.getElementById("orchThreadsMinPill");
  const orchThreadsPillLabel = document.getElementById("orchThreadsPillLabel");
  const orchFloatAgents = document.getElementById("orchFloatingAgents");
  const orchFloatQueue = document.getElementById("orchFloatingQueue");
  let orchThreadsMinimized = true;
  let orchThreadsLastCount = 0;
  let orchThreadsLastActive = 0;
  try { orchThreadsMinimized = window.localStorage.getItem("fw_orch_threads_min") !== "0"; } catch (_) { orchThreadsMinimized = true; }

  function syncOrchThreadsVisibility() {
    const hasCards = orchSubStrip && orchSubStrip.childElementCount > 0;
    const countText = orchThreadsLastActive > 0
      ? (orchThreadsLastActive + " active")
      : String(orchThreadsLastCount);
    if (orchThreadsCount) orchThreadsCount.textContent = countText;
    if (orchThreadsPillLabel) orchThreadsPillLabel.textContent = "Threads · " + countText;
    if (!hasCards && !orchThreadsMinimized) {
      if (orchThreadsBlock) orchThreadsBlock.hidden = true;
      if (orchThreadsMinPill) orchThreadsMinPill.hidden = true;
      return;
    }
    if (orchThreadsMinimized) {
      if (orchThreadsBlock) orchThreadsBlock.hidden = true;
      if (orchThreadsMinPill) {
        orchThreadsMinPill.hidden = false;
        orchThreadsMinPill.setAttribute("aria-expanded", "false");
      }
      if (orchThreadsMinBtn) orchThreadsMinBtn.setAttribute("aria-expanded", "false");
    } else {
      if (orchThreadsBlock) orchThreadsBlock.hidden = false;
      if (orchThreadsMinPill) {
        orchThreadsMinPill.hidden = true;
        orchThreadsMinPill.setAttribute("aria-expanded", "true");
      }
      if (orchThreadsMinBtn) orchThreadsMinBtn.setAttribute("aria-expanded", "true");
    }
  }
  function setOrchThreadsMinimized(min) {
    orchThreadsMinimized = Boolean(min);
    try { window.localStorage.setItem("fw_orch_threads_min", orchThreadsMinimized ? "1" : "0"); } catch (_) {}
    syncOrchThreadsVisibility();
  }
  if (orchThreadsMinBtn) orchThreadsMinBtn.addEventListener("click", () => setOrchThreadsMinimized(true));
  if (orchThreadsMinPill) orchThreadsMinPill.addEventListener("click", () => setOrchThreadsMinimized(false));
  window.__fwSetOrchThreadsMinimized = setOrchThreadsMinimized;

  function openInspectorOverOrch(targetThreadId) {
    if (!dlg.open) dlg.showModal();
    if (targetThreadId) loadDetail(targetThreadId);
    else loadThreads();
  }
  window.__fwOpenSubagentInspector = openInspectorOverOrch;
  if (orchInspBtn) orchInspBtn.addEventListener("click", () => openInspectorOverOrch(null));
  if (orchFloatPill) orchFloatPill.addEventListener("click", () => openInspectorOverOrch(null));

  let stripRequest = 0, stripVersion;
  window.__fwFetchSubs = (automatic = false) => {
    if (!automatic) window.__fwAdhocFetchEpoch = (window.__fwAdhocFetchEpoch || 0) + 1;
    return refreshOrchSubagentStrip();
  };
