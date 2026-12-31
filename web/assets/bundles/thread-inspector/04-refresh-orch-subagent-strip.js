  async function refreshOrchSubagentStrip() {
    const request = ++stripRequest;
    try {
      // Shared monotonic epoch: any newer /v1/adhoc read or local create/dismiss supersedes this response.
      const adhocEpoch = (window.__fwAdhocFetchEpoch ??= 0);
      const claim = window.fwDelegateEvents?.beginListRead?.();
      const [threadsRead, delegatesRead, adhocRead, t3Read] = await Promise.allSettled([
        fwPanelRead("/v1/threads?limit=20"),
        fwPanelRead(DELEGATE_LIST_URL),
        fwReadAdhoc(),
        window.__fwReadT3Subs?.()
      ]);
      const data = threadsRead.value?.data;
      let delData = delegatesRead.value?.data;
      const adhocData = adhocRead.value;
      if (request !== stripRequest) return;
      const rows = delData?.delegates ?? delData?.items ?? delData;
      const valid = Array.isArray(rows) && rows.every(item => item && typeof item === "object");
      const publish = valid && (!claim || claim());
      if (!valid) delData = null;
      else if (!publish) delData = window.__fwAllDelegates;
      const adhocStale = window.__fwAdhocFetchEpoch !== adhocEpoch || (adhocData && adhocSnapshot?.data !== adhocData);
      const errors = [];
      for (const [name, read, rows] of [
        ["Threads", threadsRead, data?.threads], ["Delegates", delegatesRead, delData?.delegates ?? delData?.items ?? delData],
        ["Ad-Hoc", adhocRead, adhocData?.threads]
      ]) {
        if (name === "Ad-Hoc" && adhocStale) continue;
        if (Array.isArray(rows)) continue;
        const why = read.status === "rejected" ? String(read.reason?.message || "") : "";
        errors.push(name + ": " + (read.status === "fulfilled" ? "invalid response" : /^HTTP \d+$/.test(why) ? why : "network error"));
      }
      const threads = data && Array.isArray(data.threads) ? data.threads : [];
      const delList = publish ? rows : (Array.isArray(window.__fwAllDelegates) ? window.__fwAllDelegates : []);
      if (publish) {
        window.__fwAllDelegates = delList;
        window.fwDelegateEvents?.onList?.(delList);
      }
      const adhocFresh = !adhocStale && adhocData && Array.isArray(adhocData.threads);
      const adhocList = adhocFresh
        ? adhocData.threads
        : (adhocStale && Array.isArray(window.__fwAllAdhocThreads) ? window.__fwAllAdhocThreads : []);
      if (adhocFresh && adhocList !== window.__fwAllAdhocThreads) {
        if (window.__fwSyncAdhocThreads) window.__fwSyncAdhocThreads(adhocList);
        else window.__fwAllAdhocThreads = adhocList;
      }
      const allSubs = [];
      const pushSub = item => allSubs.push(item);
      const normSubStatus = raw => raw ? classifySubStatus({ status: raw }).label : "";
      if (t3Read.status === "rejected") errors.push("T3 subagents unavailable");
      for (const agent of t3Read.value || []) {
        const id = agent.subagent_id;
        if (!id) continue;
        const child = bareSubagentId(agent.child_thread_id);
        pushSub({ ...agent, thread_id: child ? "t3:" + child : "t3del_" + id,
          title: agent.title || id, role: "T3", subagent_id: id });
      }
      threads.forEach((t) => {
        (t.children || []).forEach((c) => {
          pushSub({ ...c, parent_thread_id: c.parent_thread_id || t.thread_id || t.id, status: normSubStatus(c.status || c.state) });
        });
      });
      delList.forEach((d) => {
        if (!d || typeof d !== "object") return;
        const did = String(d.id || d.delegate_id || d.subagent_id || d.thread_id || "");
        pushSub({
          ...d,
          thread_id: String(d.thread_id || did),
          subagent_id: did,
          title: d.title || d.role || d.name || did,
          role: d.role || "",
          status: normSubStatus(d.status || d.state),
          provider: d.provider || "",
          model: d.model || "",
          summary: d.summary || d.task || d.prompt || "",
          updated_at: d.updated_at || d.finished_at || d.completed_at || d.started_at || d.created_at || ""
        });
      });
      adhocList.forEach((a) => {
        if (!a || typeof a !== "object") return;
        const aid = String(a.id || a.thread_id || "");
        pushSub({
          thread_id: String(a.thread_id || aid),
          subagent_id: aid,
          title: a.title || a.prompt_preview || aid,
          role: "Ad-Hoc",
          status: normSubStatus(a.status || a.state),
          provider: a.provider || "",
          model: a.model || "",
          summary: a.reply || a.error || a.prompt_preview || "",
          updated_at: a.updated_at_ms ?? a.finished_at_ms ?? a.created_at_ms ?? a.updated_at ?? a.finished_at ?? a.created_at
        });
      });

      allSubs.splice(0, allSubs.length, ...mergeSubagents(allSubs));
      // Working-panel and activity consumers use the canonical running status.
      for (const sub of allSubs) {
        if (classifySubStatus(sub).bucket === "in_progress") sub.status = "running";
      }
      const RECENT_AGENT_WINDOW_MS = 30 * 60 * 1000;
      const nowMs = Date.now();
      const running = allSubs.filter(s => classifySubStatus(s).bucket === "in_progress");
      const recentFinished = allSubs.filter((s) => {
        if (classifySubStatus(s).bucket !== "done") return false;
        const rawTs = s.updated_at || s.finished_at || s.completed_at || s.last_activity_at || s.created_at;
        if (!rawTs) return false;
        const ms = typeof rawTs === "number" ? (rawTs < 1e12 ? rawTs * 1000 : rawTs) : Date.parse(String(rawTs));
        return Number.isFinite(ms) && (nowMs - ms) >= 0 && (nowMs - ms) <= RECENT_AGENT_WINDOW_MS;
      });
      orchThreadsLastActive = running.length;
      const queued = allSubs.filter(s => classifySubStatus(s).bucket === "waiting");
      orchThreadsLastCount = running.length + queued.length + recentFinished.length;
      window.__fwOrchSubagents = {
        loaded: !errors.length, error: errors.join(", "),
        subs: allSubs,
        runningCount: errors.length && !running.length ? null : running.length,
        recentFinishedCount: recentFinished.length,
        threadCount: threads.length,
        totalSubagents: Math.max(Number((data && data.subagent_count) || 0), Number((delData && (delData.total || delData.total_count)) || 0), allSubs.length),
        fetchedAt: nowMs
      };
      try {
        window.dispatchEvent(new CustomEvent("fw:subagents-updated", { detail: window.__fwOrchSubagents }));
      } catch (_) {}
      if (typeof window.fwOrbitEmitRealTrace === "function") {
        try {
          window.fwOrbitEmitRealTrace({
            kind: "subagents_sync",
            runningCount: running.length,
            subs: running
          });
        } catch (_) {}
      }
      if (typeof window.__fwRefreshOrchPipeline === "function") {
        try { window.__fwRefreshOrchPipeline(); } catch (_) {}
      } else if (typeof window.__fwSyncFloatingAgentPill === "function") {
        try { window.__fwSyncFloatingAgentPill(); } catch (_) {}
      }
      if (typeof window.__fwRefreshChatThreadsList === "function") {
        try { window.__fwRefreshChatThreadsList(); } catch (_) {}
      }
      if (typeof window.__fwRefreshSidebarWorkers === "function") {
        try { window.__fwRefreshSidebarWorkers(); } catch (_) {}
      }
      if (typeof window.__fwPollPendingSecrets === "function") {
        try { window.__fwPollPendingSecrets(); } catch (_) {}
      }
      if (typeof window.__fwSyncFloatingAgentPill === "function") {
        try { window.__fwSyncFloatingAgentPill(); } catch (_) {}
      } else {
        if (orchFloatAgents) orchFloatAgents.textContent = "Subagents " + running.length + "/" + Math.max(Number((data && data.subagent_count) || 0), allSubs.length);
        if (orchFloatQueue) {
          const gq = (window.liveData && window.liveData.gate_queue) || {};
          const runN = Array.isArray(gq.running) ? gq.running.length : Number(gq.running || (gq.counts && gq.counts.running) || 0);
          const qN = Array.isArray(gq.queued) ? gq.queued.length : Number(gq.queued || (gq.counts && gq.counts.queued) || 0);
          orchFloatQueue.textContent = runN > 0
            ? ("CORE " + runN + " run" + (qN > 0 ? (" · " + qN + " q") : ""))
            : (qN > 0 ? ("CORE " + qN + " q") : "");
        }
      }
      window.__fwRefreshSubsConsole?.();
      const featured = running.concat(queued, allSubs.filter(s => ["done", "unknown"].includes(classifySubStatus(s).bucket))).slice(0, 3);
      if (!orchSubStrip) return;
      const version = JSON.stringify(featured.map(s => [s.thread_id, s.subagent_id, s.title, s.status, s.provider, s.model, s.summary]));
      if (stripVersion === version) return syncOrchThreadsVisibility();
      stripVersion = version;
      orchSubStrip.replaceChildren();
      featured.forEach((sub) => {
        const card = document.createElement("button");
        card.type = "button";
        card.className = "orch-sub-card";
        const top = document.createElement("div");
        top.className = "orch-sub-card-top";
        const title = document.createElement("div");
        title.className = "orch-sub-card-title";
        const dot = document.createElement("span");
        const info = classifySubStatus(sub);
        dot.className = "orch-sub-dot" + (info.bucket === "in_progress" ? " is-working" : (info.tone === "danger" ? " is-failed" : ""));
        const tText = document.createElement("span");
        tText.textContent = sub.title || sub.thread_id;
        title.append(dot, tText);
        const st = document.createElement("span");
        st.className = "orch-sub-card-status" + (info.bucket === "done" ? " is-done" : "");
        st.textContent = subStatusLabel(sub) + " ›";
        top.append(title, st);
        const metaRow = document.createElement("div");
        metaRow.className = "orch-sub-card-meta";
        metaRow.textContent = [sub.provider, sub.model].filter(Boolean).join(" · ") || "worker";
        card.append(top, metaRow);
        if (sub.summary) {
          const prev = document.createElement("div");
          prev.className = "orch-sub-card-preview";
          prev.textContent = sub.summary;
          card.appendChild(prev);
        }
        card.addEventListener("click", () => openInspectorOverOrch(sub.thread_id || sub.subagent_id));
        orchSubStrip.appendChild(card);
      });
      syncOrchThreadsVisibility();
    } catch (_) {}
  }
  const orchOpenBtn = document.getElementById("orchOpen");
  if (orchOpenBtn) orchOpenBtn.addEventListener("click", () => window.setTimeout(refreshOrchSubagentStrip, 120));
  window.setTimeout(() => {
    const op = document.getElementById("orchPage");
    if (op && op.classList.contains("is-docked-main")) refreshOrchSubagentStrip();
  }, 260);
  window.__fwRefreshOrchSubagentStrip = refreshOrchSubagentStrip;
  const ORCH_SUBAGENT_POLL_MS = 8000;
  fwVisibleInterval(() => {
    if (document.hidden) return;
    const od = document.getElementById("orchPageOverlay");
    const op = document.getElementById("orchPage");
    if (window.__fwActiveChatThreadId === "subs-console" || (od && od.open) || (op && op.classList.contains("is-docked-main"))) refreshOrchSubagentStrip();
  }, ORCH_SUBAGENT_POLL_MS, 120000);

  // Long-press (press & hold) on any provider usage card -> show what that provider is currently used on
  const puDlg = inspectorFor(document.getElementById("fwProvUsageDialog"));
  const puTitle = document.getElementById("fwPuTitle");
  const puLed = document.getElementById("fwPuLed");
  const puBody = document.getElementById("fwPuBody");
  const puClose = document.getElementById("fwPuCloseBtn");
  if (puClose && puDlg) puClose.addEventListener("click", () => puDlg.close());
  if (puDlg) puDlg.addEventListener("click", (e) => { if (e.target === puDlg) puDlg.close(); });

  // Mobile flick/swipe-down to dismiss bottom sheets (matches Settings sheet)
  function attachSheetFlickDismiss(sheetDlg, scrollBody) {
    if (!sheetDlg || sheetDlg.dataset.flickBound) return;
    sheetDlg.dataset.flickBound = "1";
    const head = sheetDlg.querySelector(".fw-ti-head");
    if (head && !sheetDlg.querySelector(".fw-sheet-grip, .fw-ti-handle")) {
      const grip = document.createElement("div");
      grip.className = "fw-sheet-grip";
      grip.style.cssText = "width:38px;height:4px;border-radius:999px;background:color-mix(in srgb,var(--ink-3) 55%,transparent);margin:8px auto 0;flex:0 0 auto;cursor:grab;";
      sheetDlg.insertBefore(grip, head);
    }
    let startY = 0, startT = 0, lastY = 0, dragging = false;
    sheetDlg.addEventListener("touchstart", (e) => {
      if (!e.touches || e.touches.length !== 1) return;
      if (e.target && e.target.closest && e.target.closest("input, textarea, select, button, a, label")) return;
      const inBody = scrollBody && scrollBody.contains(e.target);
      if (inBody && scrollBody.scrollTop > 2) return;
      startY = lastY = e.touches[0].clientY;
      startT = performance.now();
      dragging = true;
      sheetDlg.style.transition = "none";
    }, { passive: true });
    sheetDlg.addEventListener("touchmove", (e) => {
      if (!dragging || !e.touches || e.touches.length !== 1) return;
      const dy = e.touches[0].clientY - startY;
      lastY = e.touches[0].clientY;
      if (dy > 0) {
        sheetDlg.style.transform = "translateY(" + Math.round(dy) + "px)";
      } else {
        sheetDlg.style.transform = "";
      }
    }, { passive: true });
    const endDrag = () => {
      if (!dragging) return;
      dragging = false;
      const dy = lastY - startY;
      const dt = Math.max(1, performance.now() - startT);
      const vy = dy / dt;
      if (dy > 75 || (dy > 32 && vy > 0.45)) {
        sheetDlg.style.transition = "transform 160ms ease-out";
        sheetDlg.style.transform = "translateY(100%)";
        setTimeout(() => {
          inspectorFor(sheetDlg).close();
          sheetDlg.style.transition = "";
          sheetDlg.style.transform = "";
        }, 155);
      } else {
        sheetDlg.style.transition = "transform 180ms cubic-bezier(.22,1,.36,1)";
        sheetDlg.style.transform = "";
        setTimeout(() => { sheetDlg.style.transition = ""; }, 190);
      }
    };
    sheetDlg.addEventListener("touchend", endDrag, { passive: true });
    sheetDlg.addEventListener("touchcancel", endDrag, { passive: true });
  }
