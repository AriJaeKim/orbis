  function fetchThreads(force, reason) {
    const activeReq = buildThreadsListRequest(false);
    const active = pollChatList("active", activeReq.url, force, reason, activeReq.fallbacks, activeReq.childrenUrl);
    void pollDelegateList(force, reason);
    if (activeFilter === "archived") {
      const archivedReq = buildThreadsListRequest(true);
      void pollChatList("archived", archivedReq.url, force, reason, archivedReq.fallbacks);
    }
    return active;
  }

  threadError.querySelector("button").addEventListener("click", () => fetchThreads(true));
  fwOnReconnect(() => fetchThreads(true, "reconnect"));

  function updateFloatingPill() {
    updateFloatingPillCounts();
    renderMainConsoleLiveFeed();
  }
  function updateFloatingPillCounts() {
    if (!floatPill || !floatText) return;
    const runningCount = collectLiveRuns().runningItems.filter(it => it.source !== "CORE Gate").length;
    const gq = (window.liveData && window.liveData.gate_queue) ? window.liveData.gate_queue : {};
    const qRun = Array.isArray(gq.running) ? gq.running.length : (Number(gq.running) || 0);
    const qQueued = Array.isArray(gq.queued) ? gq.queued.length : (Number(gq.queued) || 0);
    const qCount = qRun + qQueued;
    if (runningCount > 0 || qCount > 0) {
      floatText.textContent = runningCount + " agents · " + qCount + " queue";
      floatPill.classList.remove("is-hidden");
    } else {
      floatPill.classList.add("is-hidden");
    }
  }

  if (filterWrap) {
    filterWrap.querySelectorAll("[data-chat-filter]").forEach((btn) => {
      btn.addEventListener("click", () => {
        activeFilter = btn.getAttribute("data-chat-filter") || "all";
        clearTimeout(searchTimer);
        if (searchInput) searchInput.value = "";
        syncScheduledSortBarVisibility(false);
        filterWrap.querySelectorAll("[data-chat-filter]").forEach((b) => b.classList.toggle("is-active", b === btn));
        syncThreadError();
        if (activeFilter === "t3") return t3Load();
        renderThreadList(allThreads, false);
        if (activeFilter === "scheduled") fetchSchedulesForChats(true);
        else if (activeFilter === "archived") fetchThreads(true);
        else if ((activeFilter === "running" || activeFilter === "completed") && !delegatesLoadedOnce) fetchThreads(true);
      });
    });
  }

  if (searchInput) {
    searchInput.addEventListener("input", () => {
      clearTimeout(searchTimer);
      const q = searchInput.value.trim();
      syncThreadError();
      syncScheduledSortBarVisibility(Boolean(q));
      if (activeFilter === "t3") return t3Render();
      if (!q) {
        renderThreadList(allThreads, false);
        return;
      }
      searchTimer = setTimeout(async () => {
        try {
          const resp = await fetch("/v1/rag/threads/search?q=" + encodeURIComponent(q) + "&limit=30", { credentials: "same-origin" });
          if (!resp.ok) throw new Error("HTTP " + resp.status);
          const data = await resp.json();
          const hits = Array.isArray(data.hits) ? data.hits : (Array.isArray(data.results) ? data.results : []);
          if (searchInput.value.trim() === q) renderThreadList(hits, true);
        } catch (_) {
          if (searchInput.value.trim() !== q) return;
          const ql = q.toLowerCase();
          renderThreadList((activeFilter === "archived" ? archivedThreads : allThreads).filter((t) => JSON.stringify(t).toLowerCase().includes(ql)), true);
        }
      }, 180);
    });
  }

  // Keyboard `g` chords (g c -> Chats, g p -> Project, g o -> Orbis, g f -> Fleet)
  let gPending = false;
  let gTimer = null;
  const resetGChord = () => { gPending = false; clearTimeout(gTimer); };
  document.addEventListener("keydown", (e) => {
    if (e.defaultPrevented || e.isComposing || e.keyCode === 229) return;
    const target = e.target;
    const tag = (target && target.tagName) ? target.tagName.toLowerCase() : "";
    const editable = tag === "input" || tag === "textarea" || tag === "select"
      || Boolean(target && (target.isContentEditable || target.closest?.('[contenteditable="true"]')));
    const modalOpen = Boolean(
      document.querySelector?.(
        "dialog[open]:not(#orchPageOverlay), #fwModelSheet.is-open, #settingsBackdrop.is-open, " +
        "[aria-modal='true'].is-open, .fw4-overlay, #fwAuthLoginOverlay"
      ) || target?.closest?.("[aria-modal='true']")
    );
    if (editable || modalOpen || e.metaKey || e.ctrlKey || e.altKey || e.shiftKey) {
      if (gPending) resetGChord();
      return;
    }
    const k = String(e.key || "").toLowerCase();
    if (k === "g" && !gPending) {
      gPending = true;
      clearTimeout(gTimer);
      gTimer = setTimeout(() => { gPending = false; }, 900);
      return;
    }
    if (gPending) {
      resetGChord();
      const map = { c: "chats", p: "project", o: "constellation", m: "monitor", f: "fleet" };
      if (map[k] && typeof window.switchTab === "function") {
        e.preventDefault();
        window.switchTab(map[k]);
      }
    }
  });

  const CHATS_THREADS_POLL_MS = 15000;

  // Left-sidebar "Workers / Subagents" tab (wired to real /v1/adhoc + /v1/delegates + /v1/live agent data)
  const sbMainTabs = document.getElementById("fwSidebarMainTabs");
  const sbSearchWrap = document.getElementById("fwChatsSearchWrap");
  const sbWorkersPane = document.getElementById("fwSidebarWorkersPane");
  const sbWorkersFilters = document.getElementById("fwSidebarWorkersFilters");
  const sbWorkersList = document.getElementById("fwSidebarWorkersList");
  const sbWorkerDetail = document.getElementById("fwSidebarWorkerDetail");
  const sbWorkersBadge = document.getElementById("fwSidebarWorkersBadge");
  const sbWorkersRefreshBtn = document.getElementById("fwSidebarWorkersRefreshBtn");
  const sbWorkersInspectorBtn = document.getElementById("fwSidebarWorkersInspectorBtn");

  let activeWorkerFilter = "all";
  let selectedWorkerKey = null;
  let adhocLoadError = "";

  function setSidebarTab(tabName) {
    activeSidebarTab = tabName === "workers" ? "workers" : "threads";
    if (sbMainTabs) {
      sbMainTabs.querySelectorAll("[data-sb-tab]").forEach((btn) => {
        const isAct = btn.getAttribute("data-sb-tab") === activeSidebarTab;
        btn.classList.toggle("is-active", isAct);
        btn.setAttribute("aria-selected", String(isAct));
      });
    }
    const isWorkers = activeSidebarTab === "workers";
    if (sbSearchWrap) sbSearchWrap.hidden = isWorkers;
    if (filterWrap) filterWrap.hidden = isWorkers;
    syncScheduledSortBarVisibility();
    if (listEl) listEl.hidden = isWorkers;
    syncThreadError();
    if (sbWorkersPane) sbWorkersPane.hidden = !isWorkers;
    if (isWorkers) {
      renderWorkersTab();
      if (window.__fwFetchSubs) window.__fwFetchSubs();
      else fetchAdhocWorkers();
    }
  }

  function isOpenWorker(item) {
    const { bucket } = classifySubStatus(item);
    return bucket === "in_progress" || bucket === "waiting";
  }

  function collectWorkersAndSubagents(sortRows = true) {
    const out = [];
    const seen = new Set();

    // 1. Ephemeral Ad-Hoc background threads (/v1/adhoc)
    (Array.isArray(window.__fwAllAdhocThreads) ? window.__fwAllAdhocThreads : []).forEach((t) => {
      if (!t || typeof t !== "object") return;
      const aid = String(t.id || "");
      if (!aid) return;
      const key = "adhoc:" + aid;
      if (seen.has(key)) return;
      seen.add(key);
      const st = normStatus(t) || "unknown";
      out.push({
        key,
        id: aid,
        threadId: String(t.thread_id || aid),
        kind: "Ad-Hoc",
        title: String(t.prompt_preview || t.title || aid),
        status: st,
        provider: String(t.provider || ""),
        model: String(t.model || ""),
        snippet: String(t.reply || t.error || t.prompt_preview || "").slice(0, 140),
        promptText: String(t.prompt || t.prompt_preview || ""),
        detailText: String(t.reply || t.error || ""),
        updatedAt: adhocIso(t),
        host: window.fwHost?.html(t),
        canDeleteAdhoc: true
      });
    });

    // 2. Delegates & live subagents (/v1/delegates + window.__fwOrchSubagents.subs)
    collectSubagentEntries().forEach((d) => {
      const sid = String(d.thread_id || d.subagent_id || d.delegate_id || d.id || "");
      if (!sid) return;
      const key = "sub:" + sid;
      if (seen.has(key) || seen.has("adhoc:" + (d.subagent_id || sid))) return;
      seen.add(key);
      const st = classifySubStatus(d).label;
      const rawSubTitle = String(d.title || d.role || d.name || sid);
      const compactSubTitle = (typeof window.__fwCompactThreadLabel === "function")
        ? window.__fwCompactThreadLabel(rawSubTitle, sid)
        : rawSubTitle;
      out.push({
        key,
        id: String(d.id || d.subagent_id || d.delegate_id || sid),
        threadId: String(d.thread_id || ""),
        kind: "Subagent",
        title: compactSubTitle,
        status: st,
        provider: String(d.provider || ""),
        model: String(d.model || ""),
        snippet: String(d.summary || d.task || d.prompt || "").slice(0, 140),
        promptText: String(d.task || d.prompt || ""),
        detailText: String(d.summary || d.output || d.error || ""),
        updatedAt: String(d.updated_at || d.finished_at || d.started_at || d.created_at || ""),
        host: window.fwHost?.html(d),
        isSubagent: true
      });
    });

    // 3. Live /v1/live runners: CORE gate queue, remote tasks, and active agents
    const ld = window.liveData;
    if (ld && typeof ld === "object") {
      const gq = ld.gate_queue || {};
      const pushGate = (g, idx, stLabel) => {
        if (!g || typeof g !== "object") return;
        const gid = String(g.id || g.job_id || g.pr || (stLabel + "-" + idx));
        const key = "gate:" + gid;
        if (seen.has(key)) return;
        seen.add(key);
        const subMeta = [g.branch, g.stage, g.runner_host].filter(Boolean).join(" · ");
        out.push({
          key,
          id: gid,
          threadId: "",
          kind: "CORE Gate",
          title: String(g.title || (g.pr ? ("PR #" + g.pr + " verification") : ("Gate job " + gid))),
          status: stLabel,
          provider: String(g.runner_host || "local"),
          model: String(g.stage || ""),
          snippet: subMeta || ("Gate status: " + stLabel),
          promptText: String(g.cmd || g.branch || ""),
          detailText: [g.status && ("Status: " + g.status), g.branch && ("Branch: " + g.branch), g.runner_host && ("Runner: " + g.runner_host), g.head_sha && ("Head: " +
            g.head_sha)].filter(Boolean).join("\n"),
          updatedAt: String(g.started_at || g.queued_at || ld.generated_at || "")
        });
      };
      if (Array.isArray(gq.running)) gq.running.forEach((g, i) => pushGate(g, i, "running"));
      if (Array.isArray(gq.queued)) gq.queued.forEach((g, i) => pushGate(g, i, "queued"));

      if (Array.isArray(ld.remote_tasks)) {
        ld.remote_tasks.forEach((rt, i) => {
          if (!rt || typeof rt !== "object") return;
          const rid = String(rt.id || rt.task_id || ("remote-" + i));
          const key = "remote:" + rid;
          if (seen.has(key)) return;
          seen.add(key);
          out.push({
            key,
            id: rid,
            threadId: String(rt.thread_id || ""),
            kind: "Remote",
            title: String(rt.title || rt.task || rt.host || rid),
            status: normStatus(rt) || "running",
            provider: String(rt.host || rt.provider || "Tailscale"),
            model: String(rt.model || ""),
            snippet: String(rt.summary || rt.status || rt.host || "").slice(0, 140),
            promptText: String(rt.prompt || rt.task || ""),
            detailText: String(rt.summary || rt.output || ""),
            updatedAt: String(rt.updated_at || rt.started_at || "")
          });
        });
      }

      const aa = ld.active_agents || {};
      const liveAgentArr = Array.isArray(aa.items) ? aa.items : (Array.isArray(aa.agents) ? aa.agents : (Array.isArray(aa.sessions) ? aa.sessions : []));
      liveAgentArr.forEach((ag, i) => {
        if (!ag || typeof ag !== "object") return;
        const agId = String(ag.id || ag.thread_id || ag.session_id || ag.name || ("live-agent-" + i));
        const key = "liveag:" + agId;
        if (seen.has(key) || seen.has("sub:" + agId)) return;
        seen.add(key);
        out.push({
          key,
          id: agId,
          threadId: String(ag.thread_id || ""),
          kind: "Live Agent",
          title: String(ag.title || ag.role || ag.name || agId),
          status: normStatus(ag) || "running",
          provider: String(ag.provider || ""),
          model: String(ag.model || ""),
          snippet: String(ag.summary || ag.task || ag.status || "").slice(0, 140),
          promptText: String(ag.task || ag.prompt || ""),
          detailText: String(ag.summary || ag.detail || ""),
          updatedAt: String(ag.updated_at || ld.generated_at || "")
        });
      });

      const byProv = aa.t3 && aa.t3.by_provider && typeof aa.t3.by_provider === "object" ? aa.t3.by_provider : null;
      if (byProv) {
        Object.entries(byProv).forEach(([provKey, cnt]) => {
          const n = Number(cnt || 0);
          if (n <= 0) return;
          const key = "t3prov:" + provKey;
          if (seen.has(key)) return;
          seen.add(key);
          out.push({
            key,
            id: provKey,
            threadId: "",
            kind: "T3 Active",
            title: provKey + " (" + n + " active " + (n === 1 ? "run" : "runs") + ")",
            status: "running",
            provider: provKey,
            model: "",
            snippet: "Live active runner telemetry from /v1/live",
            promptText: "",
            detailText: "Provider: " + provKey + "\nActive runs: " + n + (aa.t3.running_runs != null ? ("\nTotal T3 running runs: " + aa.t3.running_runs) : ""),
            updatedAt: String(ld.generated_at || "")
          });
        });
      }
    }

    if (sortRows) out.sort((a, b) => {
      const ar = isOpenWorker(a) ? 0 : 1;
      const br = isOpenWorker(b) ? 0 : 1;
      if (ar !== br) return ar - br;
      return String(b.updatedAt || "").localeCompare(String(a.updatedAt || ""));
    });
    return out;
  }

  let workerDetail = null;
  function renderWorkerDetailPanel(item) {
    if (!sbWorkerDetail) return;
    // Items are flat, immutable projections. Include action targets and full output,
    // even when neither the 140-character snippet nor the timestamp changes.
    if (!item && sbWorkerDetail.hidden) return;
    if (item && workerDetail && Object.keys(item).length === Object.keys(workerDetail).length
        && Object.keys(item).every(key => item[key] === workerDetail[key])) return;
    workerDetail = item;
    if (!item) {
      sbWorkerDetail.hidden = true;
      sbWorkerDetail.replaceChildren();
      return;
    }
    sbWorkerDetail.hidden = false;
    const provMeta = [item.provider, item.model].filter(Boolean).join(" · ");
    const stTone = classifySubStatus(item).tone;
    sbWorkerDetail.innerHTML =
      '<div class="fw-sb-wd-head">' +
        '<div class="fw-sb-wd-title-wrap">' +
          '<span class="tag ' + stTone + ' mono">' + esc(item.kind + " · " + item.status) + '</span>' +
          '<div class="fw-sb-wd-title">' + esc(item.title) + '</div>' +
        '</div>' +
        '<button class="mini-btn fw-sb-wd-close" type="button" id="fwSbWdCloseBtn" aria-label="Close worker details">&times;</button>' +
      '</div>' +
      (provMeta || item.updatedAt ? '<div class="fw-sb-wd-meta mono">' + esc([provMeta, item.id, item.updatedAt].filter(Boolean).join(" · ")) + '</div>' : '') +
      (item.promptText ? '<div class="fw-sb-wd-sec"><div class="fw-sb-wd-lbl">Task / Prompt</div><div class="fw-sb-wd-body">' + esc(item.promptText) + '</div></div>' : '') +
      (item.detailText ? '<div class="fw-sb-wd-sec"><div class="fw-sb-wd-lbl">Latest Output / Status</div><div class="fw-sb-wd-body">' + esc(item.detailText) + '</div></div>' : '') +
      '<div class="fw-sb-wd-actions">' +
        (item.threadId ? '<button class="mini-btn is-accent" type="button" id="fwSbWdOpenThreadBtn">Open Thread</button>' : '') +
        (item.isSubagent ? '<button class="mini-btn" type="button" id="fwSbWdInspectBtn">Inspect Trace</button>' : '') +
        (item.canDeleteAdhoc && !isRunningStatus(item.status) ? '<button class="mini-btn" type="button" id="fwSbWdDismissBtn">Dismiss</button>' : '') +
      '</div>';

    const closeDetBtn = document.getElementById("fwSbWdCloseBtn");
    if (closeDetBtn) {
      closeDetBtn.addEventListener("click", () => {
        selectedWorkerKey = null;
        renderWorkersTab();
      });
    }
    const openThrBtn = document.getElementById("fwSbWdOpenThreadBtn");
    if (openThrBtn && item.threadId) {
      openThrBtn.addEventListener("click", () => loadThread(item.threadId));
    }
    const inspDetBtn = document.getElementById("fwSbWdInspectBtn");
    if (inspDetBtn) {
      inspDetBtn.addEventListener("click", () => {
        setDrawerOpen(false);
        if (typeof window.__fwOpenSubagentInspector === "function") {
          window.__fwOpenSubagentInspector(item.threadId || item.id || null);
        } else {
          openInspector();
        }
      });
    }
    const dismissBtn = document.getElementById("fwSbWdDismissBtn");
    if (dismissBtn && item.canDeleteAdhoc) {
      dismissBtn.addEventListener("click", async () => {
        window.__fwAdhocFetchEpoch = (Number(window.__fwAdhocFetchEpoch) || 0) + 1;
        try {
          const resp = await fetch("/v1/adhoc/" + encodeURIComponent(item.id), { method: "DELETE", credentials: "same-origin" });
          if (!resp.ok) throw new Error(adhocErrText(await resp.json().catch(() => null), resp.status));
          fwPanelReadsInvalidate();
          selectedWorkerKey = null;
        } catch (err) {
          window.showToast?.("Dismiss failed: " + ((err && err.message) || "network_error"));
        }
        fetchAdhocWorkers();
      });
    }
  }

  let workerListVersion;
