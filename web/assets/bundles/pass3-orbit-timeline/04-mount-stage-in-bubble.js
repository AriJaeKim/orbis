  function mountStageInBubble(bubbleEl, modeLabel) {
    if (!bubbleEl) return null;
    bubbleEl.classList.add("fw-p3-enhanced");

    const STAGE_COLLAPSE_KEY = "fw_chat_stage_collapsed";
    let isCollapsed = false;
    try { isCollapsed = localStorage.getItem(STAGE_COLLAPSE_KEY) === "1"; } catch (_) {}

    const liveTextBox = document.createElement("div");
    liveTextBox.className = "fw-p3-live-text";
    liveTextBox.hidden = true;

    const stageBar = document.createElement("div");
    stageBar.className = "fw-p3-stage-bar";

    const stageMeta = document.createElement("span");
    stageMeta.className = "fw-p3-stage-meta";
    const stageMetaText = document.createElement("span");
    stageMetaText.className = "fw-p3-stage-meta-text";
    stageMetaText.textContent = modeLabel || "Live execution stream";
    stageMeta.appendChild(stageMetaText);

    const stageActions = document.createElement("span");
    stageActions.className = "fw-p3-stage-actions";

    const toggleBtn = document.createElement("button");
    toggleBtn.type = "button";
    toggleBtn.className = "fw-p3-view-toggle";
    const toggleIcon = document.createElement("span");
    toggleIcon.style.cssText = "display:inline-flex;align-items:center;";
    const toggleLabel = document.createElement("span");
    toggleBtn.append(toggleIcon, toggleLabel);

    const collapseBtn = document.createElement("button");
    collapseBtn.type = "button";
    collapseBtn.className = "fw-p3-collapse-btn";
    collapseBtn.setAttribute("aria-expanded", String(!isCollapsed));
    const collapseIcon = document.createElement("span");
    collapseIcon.style.cssText = "display:inline-flex;align-items:center;";
    collapseIcon.appendChild(makeSvg("chevronDown"));
    const collapseLabel = document.createElement("span");
    collapseLabel.textContent = isCollapsed ? "Expand" : "Collapse";
    collapseBtn.append(collapseIcon, collapseLabel);

    stageActions.append(toggleBtn, collapseBtn);
    stageBar.append(stageMeta, stageActions);

    const orbitHost = document.createElement("div");
    orbitHost.className = "fw-p3-orbit-host";

    const timelineHost = document.createElement("div");
    timelineHost.className = "fw-p3-timeline-host";

    bubbleEl.append(liveTextBox, stageBar, orbitHost, timelineHost);

    let orbitInst = null;
    let currentView = resolveChatStageView();
    let inView = typeof window.IntersectionObserver !== "function";

    function updateLiveText(snap) {
      if (!snap || typeof snap !== "object") {
        liveTextBox.hidden = true;
        return;
      }
      const err = snap.error ? String(snap.error).trim() : "";
      const reply = (snap.reply || snap.response) ? String(snap.reply || snap.response).trim() : "";
      let text = "";
      let isErr = false;
      if (err) {
        text = "Error: " + err;
        isErr = true;
      } else if (reply) {
        text = reply;
      } else if (Array.isArray(snap.events) && snap.events.length) {
        const deltas = [];
        let latestStatus = "";
        for (let i = 0; i < snap.events.length; i += 1) {
          const ev = snap.events[i];
          if (!ev || typeof ev !== "object") continue;
          const k = String(ev.kind || ev.type || "").toLowerCase();
          if (k === "delta" && (ev.delta || ev.text || ev.detail)) {
            deltas.push(String(ev.delta || ev.text || ev.detail));
          } else if (ev.detail || ev.title) {
            latestStatus = String(ev.detail || ev.title).trim();
          }
        }
        text = deltas.length ? deltas.join("").trim() : latestStatus;
      }
      if (!text) {
        liveTextBox.hidden = true;
        return;
      }
      liveTextBox.hidden = false;
      liveTextBox.classList.toggle("is-error", isErr);
      if (liveTextBox.textContent === text) return;
      const follow = liveTextBox.scrollHeight - liveTextBox.clientHeight - liveTextBox.scrollTop <= 12;
      liveTextBox.textContent = text;
      if (follow) liveTextBox.scrollTop = liveTextBox.scrollHeight;
    }

    function ensureOrbitMounted() {
      if (orbitInst) return;
      if (!window.FwOrbisTraceOrbit) {
        // Without the script the orbit panel would stay empty. Choosing 3D Orbit again retries.
        const showLoaded = () => {
          if (disposed || currentView !== "orbit") return;
          setStageView(window.FwOrbisTraceOrbit ? "orbit" : "timeline", false);
        };
        const styleLoad = Promise.all([
          window.fwLoadStyle?.("fwOrbisTraceOrbitCss")?.catch?.(() => {}),
          window.fwLoadStyle?.("fwOrbisTraceOrbitCssB")?.catch?.(() => {}),
        ]);
        const scriptLoad = window.fwLoadScript?.("fwOrbisTraceOrbitScript");
        if (!scriptLoad) return;
        Promise.all([styleLoad, scriptLoad]).then(showLoaded, showLoaded);
        return;
      }
      try {
        orbitInst = window.FwOrbisTraceOrbit.mount(orbitHost, {
          initialView: "orbit",
          consoleLabel: "Console / Timeline",
          pollAdhoc: false,
          syncHostGlobals: false,
          onToggleView: (next) => {
            if (next === "console") {
              setStageView("timeline", true);
            }
          }
        });
      } catch (_) {}
    }

    function applyCollapseState() {
      const showOrbit = currentView === "orbit";
      orbitHost.hidden = isCollapsed || !showOrbit;
      orbitInst?.setSuspended(orbitHost.hidden || !inView);
      timelineHost.hidden = isCollapsed || showOrbit;
      collapseBtn.setAttribute("aria-expanded", String(!isCollapsed));
      collapseLabel.textContent = isCollapsed ? "Expand" : "Collapse";
      toggleBtn.hidden = isCollapsed;
    }

    function setStageView(nextView, isUser) {
      currentView = nextView === "orbit" ? "orbit" : "timeline";
      if (isUser) userPinnedChatView = currentView;
      const showOrbit = currentView === "orbit";

      toggleBtn.classList.toggle("is-orbit", !showOrbit);
      toggleBtn.setAttribute("aria-pressed", String(showOrbit));
      toggleIcon.replaceChildren(makeSvg(showOrbit ? "timeline" : "orbit"));
      toggleLabel.textContent = showOrbit ? "Timeline" : "3D Orbit";
      stageMetaText.textContent = showOrbit ? "3D Orbit" : "Timeline";

      applyCollapseState();

      if (inView && !isCollapsed) {
        if (showOrbit) {
          ensureOrbitMounted();
          if (orbitInst) {
            orbitInst.setView("orbit");
            orbitInst.updateTrace(PromptTraceStore.getSnapshot());
          }
        } else {
          renderInlineTimelineInto(timelineHost, PromptTraceStore.getSnapshot(), window.__fwOrchSubagents);
        }
      }
    }

    toggleBtn.addEventListener("click", () => {
      setStageView(currentView === "orbit" ? "timeline" : "orbit", true);
    });

    collapseBtn.addEventListener("click", () => {
      isCollapsed = !isCollapsed;
      try { localStorage.setItem(STAGE_COLLAPSE_KEY, isCollapsed ? "1" : "0"); } catch (_) {}
      setStageView(currentView, false);
      if (activeStageCtl?.bubble === bubbleEl) syncStageAdhoc();
    });

    // Ingestion stays synchronous. Only the latest composite needs painting.
    let stageFrame = null, disposed = false;
    function paintStage() {
      stageFrame = null;
      if (disposed || !inView) return;
      const snap = PromptTraceStore.getSnapshot();
      updateLiveText(snap);
      if (orbitInst && !orbitHost.hidden) {
        try { orbitInst.updateTrace(snap); } catch (_) {}
      }
      if (!timelineHost.hidden) renderInlineTimelineInto(timelineHost, snap, window.__fwOrchSubagents);
    }
    function scheduleStage(snap) {
      if (disposed || !inView) return;
      if (snap.done) {
        if (stageFrame !== null) window.cancelAnimationFrame(stageFrame);
        paintStage();
      } else if (stageFrame === null) stageFrame = window.requestAnimationFrame(paintStage);
    }
    const unsub = PromptTraceStore.subscribe(scheduleStage);
    setStageView(currentView, false);
    if (inView) updateLiveText(PromptTraceStore.getSnapshot());
    let visibility;
    if (!inView) {
      visibility = new window.IntersectionObserver(entries => {
        if (disposed) return;
        inView = entries.at(-1).isIntersecting;
        if (activeStageCtl?.bubble === bubbleEl) syncStageAdhoc();
        if (!inView) {
          orbitInst?.setSuspended(true);
          if (stageFrame !== null) window.cancelAnimationFrame(stageFrame);
          stageFrame = null;
          return;
        }
        setStageView(currentView, false);
        updateLiveText(PromptTraceStore.getSnapshot());
      }, { rootMargin: "200px" });
      visibility.observe(bubbleEl);
    }

    return {
      bubble: bubbleEl,
      needsAdhoc: () => inView && !isCollapsed,
      setStageView: setStageView,
      syncDefaultMode: () => {
        if (!userPinnedChatView) {
          setStageView(resolveChatStageView(), false);
        }
      },
      refresh: () => {
        if (stageFrame !== null) window.cancelAnimationFrame(stageFrame);
        paintStage();
      },
      destroy: () => {
        disposed = true;
        visibility?.disconnect();
        if (stageFrame !== null) window.cancelAnimationFrame(stageFrame);
        try { unsub(); } catch (_) {}
        if (orbitInst) {
          try { orbitInst.destroy(); } catch (_) {}
          orbitInst = null;
        }
      }
    };
  }

  /* ── Standalone Delegate Finished Milestones in Chat Stream ──────────── */

  // The merged feed is paged even on successful reads. Keep recent observations
  // across gaps, but bound missing IDs when terminal rows fall off the feed.
  const runningDelegates = new Map();
  const DELEGATE_HISTORY_LIMIT = 2048;
  const DELEGATE_UNSEEN_MS = 30 * 60 * 1000;
  function processDelegateTransitions(subSnap) {
    const now = Date.now();
    const subs = subSnap && Array.isArray(subSnap.subs) ? subSnap.subs : [];
    const stream = document.getElementById("orchStream");
    subs.forEach((s) => {
      const id = String(s.thread_id || s.subagent_id || s.id || "");
      if (!id) return;
      const nextSt = String(s.status || "").toLowerCase();
      if (["running", "working", "active", "starting"].includes(nextSt)) {
        // Refresh insertion order so frequently observed long runs survive churn.
        runningDelegates.delete(id);
        runningDelegates.set(id, now);
        return;
      }
      if (runningDelegates.delete(id) && ["completed", "done", "ok", "finished"].includes(nextSt) && stream) {
        const wrap = document.createElement("div");
        wrap.className = "fw-p3-stream-milestone";
        wrap.setAttribute("data-delegate-milestone", id);
        const det = buildCollapsibleRow({
          key: "stream-del-" + id,
          cls: "is-delegate-done",
          icon: "check",
          title: delegateTitle(s, id),
          pillText: [s.provider, s.model].filter(Boolean).join(" / ") || "done",
          pillCls: "is-done",
          detail: String(s.summary || "").trim() || ("Thread " + id + " finished."),
          openKeys: null
        });
        wrap.appendChild(det);
        const workingEl = document.getElementById("fwOrchWorkingBubble");
        if (workingEl && workingEl.parentNode === stream) {
          stream.insertBefore(wrap, workingEl);
        } else {
          stream.appendChild(wrap);
        }
      }
    });
    const limit = Math.max(DELEGATE_HISTORY_LIMIT, subs.length);
    const partial = subSnap?.loaded === false || subSnap?.partial || subSnap?.error;
    for (const [id, lastSeen] of runningDelegates) {
      if (runningDelegates.size <= limit && (partial || now - lastSeen < DELEGATE_UNSEEN_MS)) break;
      runningDelegates.delete(id);
    }
  }

  /* ── Offline Pending-Send Queue & Auto-Flush on /v1/live Reconnect ──── */

  const offlineQueue = [];
  let flushingOffline = false;
  window.__fwPendingOfflinePrompts = offlineQueue;

  // The reply marks delivery order. A newer online turn may have finished while
  // this queued prompt was paused, so move only the pending row.
  window.addEventListener("fw:orch-prompt-finished", ({ detail }) => {
    const item = offlineQueue[0];
    const row = item?.entry?.row;
    if (!detail?.ok || !item?.sending || detail.promptId !== item.id || !row?.isConnected) return;
    const replies = row.parentElement.querySelectorAll(':scope > .orch-entry[data-kind="assistant"]');
    const reply = replies[replies.length - 1];
    if (!reply || reply.dataset.rawMessage !== detail.reply ||
        (reply.dataset.replyId && reply.dataset.replyId !== String(detail.messageId))) return;
    if (row.nextElementSibling !== reply && (row.compareDocumentPosition(reply) & window.Node.DOCUMENT_POSITION_FOLLOWING)) {
      reply.before(row);
    }
  });

  function isConnectionOffline() {
    if (typeof navigator !== "undefined" && navigator.onLine === false) return true;
    if (window.__fwTailscaleOffline === true) return true;
    return false;
  }
  window.__fwIsConnectionOffline = isConnectionOffline;

  function renderOfflinePendingBubble() {
    const stream = document.getElementById("orchStream");
    const existing = document.getElementById("fwOrchOfflineBubble");
    const working = window.__fwWorkingTurn;

    if (offlineQueue.length === 0 || working) {
      if (offlineStageCtl) {
        offlineStageCtl.destroy();
        offlineStageCtl = null;
      }
      if (existing) existing.remove();
      return;
    }

    const headItem = offlineQueue[0];
    PromptTraceStore.setPendingConnection(headItem);
    const message = headItem.failed || (headItem.sending ? "Sending…" : "Pending send · waiting for connection");
    if (existing && existing.dataset.status !== message) {
      offlineStageCtl?.destroy();
      offlineStageCtl = null;
      existing.remove();
    }

    if (existing && offlineStageCtl) {
      const cntEl = existing.querySelector("[data-fw-offline-count]");
      if (cntEl) {
        cntEl.textContent = offlineQueue.length === 1
          ? "1 queued prompt"
          : (offlineQueue.length + " queued prompts");
      }
      offlineStageCtl.refresh();
      return;
    }

    if (!stream) return;
    const wrap = document.createElement("div");
    wrap.id = "fwOrchOfflineBubble";
    wrap.className = "fw-working-bubble fw-gem-activity-card";
    wrap.setAttribute("role", "status");
    wrap.setAttribute("aria-live", "polite");

    const top = document.createElement("div");
    top.className = "fw-work-top";
    const dot = document.createElement("span");
    dot.className = "fw-gem-dot is-pending-conn";
    dot.setAttribute("aria-hidden", "true");
    const txt = document.createElement("span");
    txt.className = "fw-work-text";
    wrap.dataset.status = message;
    txt.textContent = message;
    if (headItem.failed) {
      for (const label of ["Retry", "Remove from queue"]) {
        const button = document.createElement("button");
        button.type = "button";
        button.className = "mini-btn";
        button.textContent = label;
        button.addEventListener("click", () => {
          if (offlineQueue[0] !== headItem || headItem.sending) return;
          if (label === "Retry") {
            if (!confirm("Check the original thread first. Retrying may repeat a delivered prompt. Retry now?")) return;
            headItem.failed = "";
            flushOfflineQueue();
          } else {
            offlineQueue.shift();
            if (headItem.entry?.pendingStateEl) headItem.entry.pendingStateEl.textContent = "Removed from queue";
          }
          renderOfflinePendingBubble();
        });
        txt.append(button);
      }
    }
    const chip = document.createElement("span");
    chip.className = "fw-work-chip mono";
    chip.setAttribute("data-fw-offline-count", "1");
    chip.textContent = offlineQueue.length === 1 ? "1 queued prompt" : (offlineQueue.length + " queued prompts");
    top.append(dot, txt, chip);

    wrap.appendChild(top);
    stream.appendChild(wrap);
    stream.scrollTop = stream.scrollHeight;

    offlineStageCtl = mountStageInBubble(wrap, message);
  }

  function attachCancelButton(entry, itemId) {
    if (!entry || !entry.row) return;
    const footer = entry.row.querySelector(".fw-pending-conn-status");
    if (!footer || footer.querySelector(".fw-pending-conn-cancel")) return;
    const cancelBtn = document.createElement("button");
    cancelBtn.type = "button";
    cancelBtn.className = "fw-pending-conn-cancel";
    cancelBtn.textContent = "Cancel";
    cancelBtn.addEventListener("click", () => {
      const idx = offlineQueue.findIndex((q) => q.id === itemId);
      if (idx < 0 || offlineQueue[idx].sending) return;
      const [removed] = offlineQueue.splice(idx, 1);
      if (entry.pendingStateEl) {
        entry.pendingStateEl.textContent = removed.failed ? "Removed from queue" : "Cancelled before send";
      }
      cancelBtn.remove();
      renderOfflinePendingBubble();
    });
    footer.appendChild(cancelBtn);
  }

  function queueOfflinePrompt(message) {
    const clean = String(message || "").trim();
    if (!clean) return null;
    const { thread, route } = window.__fwComposerSnapshot();
    const id = "offline_" + Date.now() + "_" + Math.random().toString(36).slice(2, 7);
    const createdAt = Date.now();
    const pendingTime = new Date(createdAt).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
    // Only acknowledged user turns belong in outgoing conversation history.
    const entry = typeof window.__fwOrchAddEntry === "function"
      ? window.__fwOrchAddEntry("user-pending", "You", clean, { pendingConnection: true, pendingTime: pendingTime })
      : null;
    if (entry?.row) {
      // The dispatcher passes rawMessage as the displayed turn to deduplicate.
      // Pending rows have no turn in history yet, even if a prior turn has identical text.
      entry.pendingText = clean;
      entry.row.dataset.rawMessage = "";
      entry.row.querySelector(".fw-md-copy")?.addEventListener("click", (event) => {
        if (!entry.pendingText) return;
        event.stopPropagation();
        window.fwCopyTextToClipboard(entry.pendingText, event.currentTarget, "Copy");
      });
    }
    const item = { id, text: clean, createdAt, entry, thread, route };
    offlineQueue.push(item);
    attachCancelButton(entry, id);
    renderOfflinePendingBubble();
    if (typeof window.showToast === "function") {
      window.showToast("Pending send · waiting for connection");
    }
    return item;
  }
  window.__fwQueueOfflinePrompt = queueOfflinePrompt;

  function markEntryFlushed(entry) {
    if (!entry || !entry.row) return;
    entry.row.dataset.rawMessage = entry.pendingText;
    delete entry.pendingText;
    entry.row.dataset.kind = "user";
    const footer = entry.row.querySelector(".fw-pending-conn-status");
    if (!footer) return;
    footer.classList.add("is-sent");
    const iconWrap = footer.querySelector(".fw-pending-conn-icon");
    if (iconWrap) iconWrap.replaceChildren(makeSvg("check"));
    if (entry.pendingStateEl) {
      entry.pendingStateEl.textContent = "Sent · connection restored";
    }
    const cancelBtn = footer.querySelector(".fw-pending-conn-cancel");
    if (cancelBtn) cancelBtn.remove();
  }

