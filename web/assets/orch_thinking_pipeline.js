(function initOrchPipelineTracker() {
  "use strict";
  const pillBtn = document.getElementById("orchPipelineTogglePill");
  const pillDot = document.getElementById("orchPipelinePillDot");
  const pillLabel = document.getElementById("orchPipelinePillLabel");
  const card = document.getElementById("orchPipelineCard");
  const cardDot = document.getElementById("orchPipelineCardDot");
  const cardMeta = document.getElementById("orchPipelineCardMeta");
  const stagesHost = document.getElementById("orchPipelineStages");
  if (!pillBtn || !card || !stagesHost) return;
  const closeBtn = document.getElementById("orchPipelineCloseBtn");
  function setCardOpen(open) {
    card.hidden = !open;
    pillBtn.setAttribute("aria-expanded", String(Boolean(open)));
  }
  pillBtn.addEventListener("click", () => {
    setCardOpen(card.hidden);
    renderPipelineTracker();
  });
  closeBtn?.addEventListener("click", () => setCardOpen(false));
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !card.hidden && !e.defaultPrevented && !window.__fwLayerOccluded?.(card)) {
      e.preventDefault();
      setCardOpen(false);
    }
  });

  function isLiveRunningState(raw) {
    const s = String(raw || "").trim().toLowerCase();
    return s === "running" || s === "working" || s === "active" || s === "starting" || s === "in_progress" || s === "busy";
  }

  function cleanAgentLabel(raw) {
    const s = String(raw || "").replace(/\s+/g, " ").trim();
    if (!s) return "";
    return s.length > 26 ? (s.slice(0, 24) + "…") : s;
  }

  function collectUnifiedLiveAgents(ld, subSnap, prompting) {
    const activeMap = new Map();
    const allMap = new Map();
    const addAgent = (idKey, label, role, isActive) => {
      const k = String(idKey || label || "").trim().toLowerCase();
      if (!k) return;
      const niceLabel = cleanAgentLabel(label || role || idKey);
      const niceRole = cleanAgentLabel(role || "");
      const display = (niceRole && niceLabel && niceRole.toLowerCase() !== niceLabel.toLowerCase() && niceLabel.length < 18)
        ? (niceLabel + " · " + niceRole)
        : (niceLabel || niceRole || k);
      const prev = allMap.get(k);
      const rec = { key: k, name: niceLabel || display, display, active: Boolean(isActive || (prev && prev.active)) };
      allMap.set(k, rec);
      if (rec.active) activeMap.set(k, rec);
    };
    // 1. window.__fwOrchSubagents.subs
    const subs = subSnap && Array.isArray(subSnap.subs) ? subSnap.subs : [];
    subs.forEach((s, idx) => {
      if (!s || typeof s !== "object") return;
      const k = s.thread_id || s.subagent_id || s.id || ("sub-" + idx);
      const st = s.status || s.state || "";
      addAgent(k, s.title || s.name || s.role || k, s.role || s.provider || "", isLiveRunningState(st));
    });
    // 2. /v1/delegates (window.__fwAllDelegates)
    const dels = Array.isArray(window.__fwAllDelegates) ? window.__fwAllDelegates : [];
    dels.forEach((d, idx) => {
      if (!d || typeof d !== "object") return;
      const k = d.thread_id || d.id || d.delegate_id || ("del-" + idx);
      const st = d.status || d.state || "";
      addAgent(k, d.title || d.role || d.name || k, d.role || d.provider || "", isLiveRunningState(st));
    });
    // 3. /v1/adhoc (window.__fwAllAdhocThreads)
    const adhocs = Array.isArray(window.__fwAllAdhocThreads) ? window.__fwAllAdhocThreads : [];
    adhocs.forEach((a, idx) => {
      if (!a || typeof a !== "object") return;
      const k = a.thread_id || a.id || ("adhoc-" + idx);
      const st = a.status || a.state || "running";
      addAgent(k, a.title || a.prompt_preview || k, a.provider || "Ad-Hoc", isLiveRunningState(st));
    });
    // 4. /v1/live active_agents + remote_tasks
    let numericLiveActive = 0;
    if (ld && typeof ld === "object") {
      const aa = ld.active_agents || {};
      if (typeof aa.count === "number" && aa.count > numericLiveActive) numericLiveActive = aa.count;
      if (aa.t3 && typeof aa.t3.running_runs === "number" && aa.t3.running_runs > numericLiveActive) {
        numericLiveActive = aa.t3.running_runs;
      }
      const liveArr = Array.isArray(aa.items)
        ? aa.items
        : (Array.isArray(aa.agents) ? aa.agents : (Array.isArray(aa.sessions) ? aa.sessions : []));
      liveArr.forEach((ag, idx) => {
        if (!ag || typeof ag !== "object") return;
        const k = ag.thread_id || ag.id || ag.session_id || ag.name || ("liveag-" + idx);
        const st = ag.status || ag.state || "running";
        const act = st ? isLiveRunningState(st) : true;
        addAgent(k, ag.title || ag.name || ag.role || k, ag.role || ag.provider || "", act);
      });
      const byProv = aa.t3 && aa.t3.by_provider && typeof aa.t3.by_provider === "object" ? aa.t3.by_provider : null;
      if (byProv) {
        let provSum = 0;
        Object.entries(byProv).forEach(([provKey, cnt]) => {
          const n = Number(cnt || 0);
          if (n <= 0) return;
          provSum += n;
          if (activeMap.size === 0 || !Array.from(activeMap.values()).some((x) => x.display.toLowerCase().includes(String(provKey).toLowerCase()))) {
            addAgent("t3prov:" + provKey, provKey + (n > 1 ? (" (" + n + ")") : ""), "", true);
          }
        });
        if (provSum > numericLiveActive) numericLiveActive = provSum;
      }
      if (Array.isArray(ld.remote_tasks)) {
        ld.remote_tasks.forEach((rt, idx) => {
          if (!rt || typeof rt !== "object") return;
          const k = rt.thread_id || rt.id || rt.task_id || ("remote-" + idx);
          const st = rt.status || rt.state || "running";
          addAgent(k, rt.title || rt.task || rt.host || k, rt.host || "Remote", isLiveRunningState(st));
        });
      }
    }
    // 5. Live T3 integration threads (same snapshot as "Running now"); keyed by thread id so daemon delegates are not double-counted.
    const t3Live = window.__fwT3Agents;
    const t3Threads = t3Live && t3Live.connected && Array.isArray(t3Live.threads) ? t3Live.threads : [];
    if (t3Threads.some((th) => th && th.id)) {
      Array.from(activeMap.keys()).forEach((k) => { if (k.indexOf("t3prov:") === 0) { activeMap.delete(k); allMap.delete(k); } });
      t3Threads.forEach((th) => { if (th && th.id) addAgent(th.id, th.title || th.id, "T3", true); });
    }
    const subRunCount = subSnap ? Number(subSnap.runningCount || 0) : 0;
    const subTotalCount = subSnap ? Number(subSnap.totalSubagents || 0) : 0;
    const activeList = Array.from(activeMap.values());
    const activeCount = Math.max(activeList.length, subRunCount, numericLiveActive, prompting ? 1 : 0);
    const totalCount = Math.max(activeCount, allMap.size, subTotalCount);
    const activeNames = activeList.map((a) => a.name).filter(Boolean);
    if (prompting && activeNames.length === 0) activeNames.push("Main Orchestrator");
    let topNamesText = "";
    if (activeNames.length > 0) {
      const shown = activeNames.slice(0, 2);
      const extra = Math.max(activeCount, activeNames.length) - shown.length;
      topNamesText = shown.join(", ") + (extra > 0 ? (" +" + extra) : "");
    }
    return {
      activeCount,
      totalCount,
      activeNames,
      topNamesText,
      allActiveNamesTitle: activeNames.join(", ")
    };
  }

  function parseGateQueueCounts(gq) {
    if (!gq || typeof gq !== "object") {
      return { gqRun: [], gqQ: [], runCount: 0, queuedCount: 0, gqDone: [], gqPassed: null };
    }
    const gqRun = Array.isArray(gq.running) ? gq.running : [];
    const gqQ = Array.isArray(gq.queued) ? gq.queued : [];
    const gqDone = Array.isArray(gq.recent_completed) ? gq.recent_completed : [];
    const counts = (gq.counts && typeof gq.counts === "object") ? gq.counts : {};
    const runCount = Array.isArray(gq.running)
      ? gq.running.length
      : (typeof gq.running === "number" ? gq.running : Number(counts.running || 0));
    const queuedCount = Array.isArray(gq.queued)
      ? gq.queued.length
      : (typeof gq.queued === "number" ? gq.queued : Number(counts.queued || 0));
    const gqPassed = typeof counts.passed === "number" ? counts.passed : null;
    return { gqRun, gqQ, runCount, queuedCount, gqDone, gqPassed };
  }

  function buildStageStates() {
    const ld = window.liveData || window.__fwLiveSnapshot || null;
    const subSnap = window.__fwOrchSubagents || null;
    const orchStatus = window.__fwLastOrchStatus || null;
    const prompting = Boolean(window.__fwOrchPromptActive);
    const { gqRun, gqQ, runCount: gqRunCount, queuedCount: gqQCount, gqDone, gqPassed } = parseGateQueueCounts(ld?.gate_queue);
    const prsObj = (ld && ld.open_prs) ? ld.open_prs : null;
    const prs = (prsObj && Array.isArray(prsObj.items)) ? prsObj.items : [];
    const prsKnown = Boolean(prsObj && prsObj.ok);
    const backlog = (ld && ld.backlog) ? ld.backlog : null;
    const backlogItems = backlog && Array.isArray(backlog.queued || backlog.queue_items)
      ? (backlog.queued || backlog.queue_items)
      : null;
    const provs = (ld && ld.providers) ? ld.providers : {};
    const svcs = (ld && ld.services) ? ld.services : {};
    const wt = window.fwNormalizeWorktrees?.(ld?.worktrees);
    const wtCount = wt?.total;
    const agentSummary = collectUnifiedLiveAgents(ld, subSnap, prompting);
    const runningAgents = agentSummary.activeCount;
    const totalAgents = agentSummary.totalCount;
    const mergedRaw = ld ? (ld.merged_prs ?? ld.merged_recent ?? ld.merged) : null;
    const mergedItems = mergedRaw && Array.isArray(mergedRaw.items || mergedRaw)
      ? (mergedRaw.items || mergedRaw)
      : null;
    // 1. Intake
    let intakeTone = "idle";
    let intakeVal = "Idle";
    let intakeSub = "No open items";
    if (prompting) {
      intakeTone = "active";
      intakeVal = "Prompting";
      intakeSub = prsKnown ? (prs.length + " open PR" + (prs.length === 1 ? "" : "s")) : "Active turn";
    } else if (backlogItems && backlogItems.length > 0) {
      intakeTone = "active";
      intakeVal = backlogItems.length + " queued";
      intakeSub = prsKnown ? (prs.length + " open PR" + (prs.length === 1 ? "" : "s")) : "Backlog";
    } else if (prsKnown) {
      intakeTone = prs.some((p) => p.isDraft) ? "active" : (prs.length > 0 ? "done" : "idle");
      intakeVal = prs.length + " open PR" + (prs.length === 1 ? "" : "s");
      const drafts = prs.filter((p) => p.isDraft).length;
      const conflicts = prs.filter((p) => String(p.mergeable || "").toUpperCase() === "CONFLICTING").length;
      intakeSub = conflicts > 0 ? (conflicts + " conflict") : (drafts > 0 ? (drafts + " draft") : "Ready");
    } else if (!ld) {
      intakeVal = "—";
      intakeSub = "Awaiting telemetry";
    }
    // 2. Route
    const targetLbl = (document.getElementById("orchTargetLabel")?.textContent || "Auto").trim();
    const provLevel = String(provs.level || "").toUpperCase();
    const t3Up = Boolean(svcs.t3_code && svcs.t3_code.up);
    const dmnUp = Boolean(svcs.usage_daemon && svcs.usage_daemon.up);
    let routeTone = "idle";
    let routeVal = targetLbl || "Auto";
    let routeSub = provLevel && provLevel !== "UNKNOWN" ? ("Pace " + provLevel) : (t3Up ? "T3 UP" : "Pace-aware");
    if (prompting) {
      routeTone = "active";
      routeVal = (orchStatus && (orchStatus.model || orchStatus.provider)) || window.__fwLastRoutedModel || targetLbl || "Auto";
      routeSub = "Routing live";
    } else if (provLevel === "STOP") {
      routeTone = "warn";
      routeSub = "Quota STOP";
    } else if (t3Up || dmnUp) {
      routeTone = "done";
    }
    // 3. Agents (unified live telemetry across /v1/delegates, /v1/adhoc, __fwOrchSubagents, /v1/live active_agents)
    let agentsTone = "idle";
    let agentsVal = "0 active";
    let agentsSub = wtCount != null
      ? wtCount + (wt.partial ? "+" : "") + " worktree" + (wtCount === 1 && !wt.partial ? "" : "s")
      : (ld ? "Worktrees unavailable" : "Standby");
    if (runningAgents > 0) {
      agentsTone = "active";
      agentsVal = runningAgents + " active";
      agentsSub = agentSummary.topNamesText || (totalAgents > runningAgents ? (totalAgents + " total") : agentsSub);
    } else if (totalAgents > 0) {
      agentsTone = "done";
      agentsVal = totalAgents + " recent";
    } else if (!subSnap && !ld) {
      agentsVal = "—";
    }
    // 4. CORE
    let coreTone = "idle";
    let coreVal = "Idle";
    let coreSub = gqPassed != null ? (gqPassed + " passed") : "No gate data";
    const lastDone = gqDone.length ? gqDone[gqDone.length - 1] : null;
    if (gqRunCount > 0) {
      coreTone = "active";
      coreVal = gqRunCount + " run" + (gqQCount > 0 ? (" · " + gqQCount + " q") : "");
      coreSub = (gqRun[0] && gqRun[0].pr != null) ? ("PR #" + gqRun[0].pr) : "Running gate";
    } else if (gqQCount > 0) {
      coreTone = "warn";
      coreVal = gqQCount + " queued";
      coreSub = (gqQ[0] && gqQ[0].pr != null) ? ("Next #" + gqQ[0].pr) : "Queued";
    } else if (lastDone && lastDone.state === "failed") {
      coreTone = "warn";
      coreVal = "PR #" + lastDone.pr + " fail";
      coreSub = Number(lastDone.failed) > 0 ? (lastDone.failed + " failed") : (lastDone.reason || "Check gate log");
    } else if (gqPassed != null) {
      coreTone = "done";
      coreVal = gqPassed + " passed";
      coreSub = lastDone ? ("Last #" + lastDone.pr) : "Queue clear";
    } else if (!ld?.gate_queue) {
      coreVal = "—";
    }
    // 5. Shipped
    let shipTone = "idle";
    let shipVal = "—";
    let shipSub = "Not reported";
    if (Array.isArray(mergedItems)) {
      shipTone = mergedItems.length > 0 ? "done" : "idle";
      shipVal = mergedItems.length + " merged";
      const latestShip = mergedItems[0];
      shipSub = latestShip && latestShip.number != null ? ("Latest #" + latestShip.number) : "Main up to date";
    } else if (gqPassed != null) {
      shipTone = gqPassed > 0 ? "done" : "idle";
      shipVal = gqPassed + " verified";
      shipSub = "CORE passed";
    }
    const stages = [
      { id: "intake", name: "Intake", tone: intakeTone, val: intakeVal, sub: intakeSub },
      { id: "route", name: "Route", tone: routeTone, val: routeVal, sub: routeSub },
      { id: "agents", name: "Agents", tone: agentsTone, val: agentsVal, sub: agentsSub, title: agentSummary.allActiveNamesTitle || "" },
      { id: "core", name: "CORE", tone: coreTone, val: coreVal, sub: coreSub },
      { id: "shipped", name: "Shipped", tone: shipTone, val: shipVal, sub: shipSub }
    ];
    const anyActive = prompting || runningAgents > 0 || gqRunCount > 0;
    const anyWarn = provLevel === "STOP" || (lastDone && lastDone.state === "failed") || gqQCount > 0;
    const pillParts = ["Pipeline"];
    if (prompting) pillParts.push("Prompting");
    if (runningAgents > 0) pillParts.push(runningAgents + " active");
    if (gqRunCount > 0 || gqQCount > 0) {
      pillParts.push((gqRunCount + gqQCount) + " CORE");
    } else if (!prompting && runningAgents === 0) {
      if (prsKnown && prs.length > 0) pillParts.push(prs.length + " PR" + (prs.length === 1 ? "" : "s"));
      else if (gqPassed != null) pillParts.push(gqPassed + " passed");
      else pillParts.push("Idle");
    }
    let floatQueueText = "";
    if (gqRunCount > 0 && gqQCount > 0) {
      floatQueueText = "CORE " + gqRunCount + " run · " + gqQCount + " q";
    } else if (gqRunCount > 0) {
      floatQueueText = "CORE " + gqRunCount + " run";
    } else if (gqQCount > 0) {
      floatQueueText = "CORE " + gqQCount + " q";
    }
    const recentDone = (subSnap && typeof subSnap.recentFinishedCount === "number")
      ? subSnap.recentFinishedCount
      : 0;
    const floatAgentsText = (runningAgents > 0 && recentDone > 0)
      ? ("Agents " + runningAgents + " run · " + recentDone + " recent")
      : (runningAgents > 0
        ? ("Agents " + runningAgents + " running")
        : (recentDone > 0
          ? ("Agents " + recentDone + " recent")
          : "Agents idle"));
    return {
      stages, anyActive, anyWarn, agentSummary,
      floatAgentsText, floatQueueText,
      pillText: pillParts.join(" · "),
      metaText: ld && ld.generated_at
        ? ("Live · " + new Date(ld.generated_at).toLocaleTimeString([], { hour: "numeric", minute: "2-digit", second: "2-digit" }))
        : (prompting ? "Live prompt" : "Live telemetry")
    };
  }

  function syncFloatingAgentPill(precomputed) {
    const info = precomputed || buildStageStates();
    const floatAgentsEl = document.getElementById("orchFloatingAgents");
    const floatQueueEl = document.getElementById("orchFloatingQueue");
    const floatPillEl = document.getElementById("orchFloatingPill");
    setProp(floatAgentsEl, "textContent", info.floatAgentsText);
    // Compact badge for Default/Vibe: shows only while agents run, hidden by CSS otherwise.
    const runMatch = /^Agents (\d+) run/.exec(String(info.floatAgentsText || ""));
    const badgeEl = document.getElementById("orchFloatingBadge");
    setProp(badgeEl, "textContent", runMatch ? (runMatch[1] + " running") : "");
    setProp(floatQueueEl, "textContent", info.floatQueueText);
    if (floatPillEl) {
      setProp(floatPillEl.dataset, "active", runMatch ? "1" : "0");
      const activeNames = info.agentSummary && info.agentSummary.allActiveNamesTitle;
      const agentTitle = activeNames ? "Active: " + activeNames : info.floatAgentsText;
      setProp(floatPillEl, "title", info.floatQueueText ? agentTitle + " · " + info.floatQueueText : agentTitle);
    }
  }

  function setProp(target, key, value) { if (target && target[key] !== value) target[key] = value; } // unchanged writes still invalidate
  let stageVersion;
  function renderPipelineTracker() {
    const info = buildStageStates();
    syncFloatingAgentPill(info);
    setProp(pillLabel, "textContent", info.pillText);
    pillBtn.classList.toggle("is-active", info.anyActive);
    const dotCls = "fw-gem-dot " + (info.anyActive ? "is-working" : (info.anyWarn ? "is-warn" : "is-ready"));
    for (const dot of [pillDot, cardDot]) setProp(dot, "className", dotCls);
    setProp(cardMeta, "textContent", info.metaText);
    if (card.hidden) return;
    const version = JSON.stringify(info.stages);
    if (stageVersion === version && stagesHost.childElementCount === info.stages.length) return;
    stageVersion = version;
    stagesHost.replaceChildren();
    info.stages.forEach((st) => {
      const el = document.createElement("div");
      el.className = "orch-pipeline-stage" + (st.tone === "active" ? " is-active" : (st.tone === "done" ? " is-done" : (st.tone === "warn" ? " is-warn" : "")));
      el.setAttribute("role", "listitem");
      if (st.title) el.title = st.title;
      const top = document.createElement("div");
      top.className = "orch-pipeline-stage-top";
      const nameSpan = document.createElement("span");
      nameSpan.textContent = st.name;
      const dot = document.createElement("span");
      dot.className = "fw-gem-dot " + (st.tone === "active" ? "is-working" : (st.tone === "done" ? "is-ready" : (st.tone === "warn" ? "is-warn" : "is-idle")));
      dot.setAttribute("aria-hidden", "true");
      top.append(nameSpan, dot);
      const val = document.createElement("div");
      val.className = "orch-pipeline-stage-val";
      val.textContent = st.val;
      const sub = document.createElement("div");
      sub.className = "orch-pipeline-stage-sub mono";
      sub.textContent = st.sub;
      el.append(top, val, sub);
      stagesHost.appendChild(el);
    });
  }
  window.__fwSyncFloatingAgentPill = () => syncFloatingAgentPill();
  let pending = false;
  window.__fwRefreshOrchPipeline = () => {
    if (pending) return;
    if (!window.requestAnimationFrame) return renderPipelineTracker();
    pending = true;
    window.requestAnimationFrame(() => {
      pending = false;
      renderPipelineTracker();
    });
  };
  renderPipelineTracker();
})();
