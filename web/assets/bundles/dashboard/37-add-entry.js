    function addEntry(kind, label, message, meta) {
      const follow = !meta?.sending && isOrchVisible() && atBottom();
      const emptyBanner = stream.querySelector(".fw-gemini-empty");
      if (emptyBanner) emptyBanner.remove();
      const row = createChatEntry(stream, kind, label, message, meta);
      let steerStateEl = null;
      let pendingStateEl = null;
      if (meta && meta.isSteer) {
        row.classList.add("is-steer-bubble");
        const steerStatusRow = document.createElement("div");
        steerStatusRow.className = "fw-steer-status";
        const steerArrow = document.createElement("span");
        steerArrow.className = "fw-steer-arrow";
        steerArrow.innerHTML = '<svg width="12" height="12" viewBox="0 0 16 16" fill="none" aria-hidden="true" style="vertical-align:-2px;' +
          'margin-right:4px;"><path d="M4 3v5.5a2 2 0 0 0 2 2h6.5M10 8l2.5 2.5L10 13" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>Steer';
        const sep1 = document.createTextNode(" · ");
        steerStateEl = document.createElement("span");
        steerStateEl.className = "fw-steer-state";
        steerStateEl.textContent = meta.steerState || "waiting to be read";
        const sep2 = document.createTextNode(" · ");
        const steerTime = document.createElement("span");
        steerTime.className = "fw-steer-time";
        steerTime.textContent = meta.steerTime || new Date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
        steerStatusRow.append(steerArrow, sep1, steerStateEl, sep2, steerTime);
        row.appendChild(steerStatusRow);
      }
      if (meta && meta.pendingConnection) {
        row.classList.add("is-pending-connection-bubble");
        const pendRow = document.createElement("div");
        pendRow.className = "fw-pending-conn-status";
        const pendIcon = document.createElement("span");
        pendIcon.className = "fw-pending-conn-icon";
        pendIcon.setAttribute("aria-hidden", "true");
        pendIcon.innerHTML = '<svg width="12" height="12" viewBox="0 0 16 16" fill="none"><circle cx="8" cy="8" r="6" stroke="currentColor" ' +
          'stroke-width="1.4"/><path d="M8 4.8v3.4l2.2 1.4" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>';
        pendingStateEl = document.createElement("span");
        pendingStateEl.className = "fw-pending-conn-state";
        pendingStateEl.textContent = "Pending send · waiting for connection";
        const pSep = document.createTextNode(" · ");
        const pTime = document.createElement("span");
        pTime.className = "fw-pending-conn-time";
        pTime.textContent = meta.pendingTime || new Date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
        pendRow.append(pendIcon, pendingStateEl, pSep, pTime);
        row.appendChild(pendRow);
      }
      const workingEl = document.getElementById("fwOrchWorkingBubble");
      const liveFeedEl = stream.querySelector("#fwMainConsoleLiveFeed");
      if (meta && meta.insertBeforeWorking && workingEl && workingEl.parentNode === stream) {
        stream.insertBefore(row, workingEl);
      } else if (liveFeedEl && liveFeedEl.parentNode === stream) {
        stream.insertBefore(row, liveFeedEl);
      } else {
        stream.append(row);
      }
      // Paged history and its cursor are owned by the history loader. Only
      // apply the live stream limit to entries added by the composer.
      if (stream.childElementCount > ORCH_PAGE.streamLimit && stream.querySelector("[data-main-history], .fw-thread-older-bar")) {
        const entries = stream.querySelectorAll(":scope > .orch-entry:not([data-main-history])");
        for (let i = 0; i < entries.length - ORCH_PAGE.streamLimit; i++) entries[i].remove();
      } else {
        while (stream.childElementCount > ORCH_PAGE.streamLimit) stream.firstElementChild.remove();
      }
      if (follow) jumpToLatest();
      else if (!meta?.sending && isOrchVisible()) {
        hasNew = true;
        chip.hidden = false;
      }
      return { row, steerStateEl, pendingStateEl };
    }

    function setStatus(label, tone, model = "n/a", ctx = "n/a") {
      const text = [label, model && model !== "n/a" && model, /^\d+(?:\.\d+)?%$/.test(ctx) && "Context: " + ctx].filter(Boolean).join(" · ");
      if (status.textContent !== text) status.textContent = text;
      if (status.dataset.tone !== tone) status.dataset.tone = tone;
    }

    const CHAT_STATUS_TIMEOUT_MS = 10000;
    let statusPending = null;
    let pipelineStatus;
    let chatPromptId = "";
    refreshOrchLiveStatus = async (reason = "poll") => {
      if (demo || (reason === "poll" && !isOrchVisible())) return;
      if (statusPending) {
        if (reason === "reconnect" && !statusPending.followUp) statusPending.queued = true;
        return;
      }
      statusPending = { followUp: reason === "followUp", queued: false };
      try {
        const statusUrl = "/v1/status" + (chatPromptId ? "?prompt=" + encodeURIComponent(chatPromptId) : "");
        const data = await fwTimedRequest(CHAT_STATUS_TIMEOUT_MS, async signal => {
          const res = await fetch(statusUrl, { cache: "no-store", credentials: "same-origin", signal });
          if (!res.ok) throw Error("status unavailable");
          return res.json();
        });
        window.__fwLastOrchStatus = data;
        window.__fwMarkLiveHeartbeat?.();
        const ctx = Number.isFinite(data.context_pct) ? data.context_pct + "%" : "";
        const isConnected = !!(data && (data.connected === true || (data.connected !== false && (data.status || data.schema_version != null))));
        setStatus(isConnected ? "Connected" : "Offline", isConnected ? "ok" : "blocked", "", ctx);
        const key = JSON.stringify([chatPromptId, data]);
        if (key !== pipelineStatus && typeof window.__fwRefreshOrchPipeline === "function") {
          pipelineStatus = key;
          try { window.__fwRefreshOrchPipeline(); } catch (_) {}
        }
      } catch { pipelineStatus = undefined; setStatus("Offline", "blocked"); }
      finally {
        const { queued } = statusPending;
        statusPending = null;
        if (queued) void refreshOrchLiveStatus("followUp");
      }
    };
    fwOnReconnect(() => refreshOrchLiveStatus("reconnect"));

    function copySelectOptions(src, dst) {
      if (!src || !dst) return;
      dst.innerHTML = "";
      Array.from(src.options).forEach((opt) => {
        const o = document.createElement("option");
        o.value = opt.value;
        o.textContent = opt.textContent;
        o.disabled = opt.disabled;
        dst.appendChild(o);
      });
      dst.value = src.value;
    }

    function syncOrchTargetFromOverview() {
      copySelectOptions($("composerEnv"), targetEnv);
      copySelectOptions($("composerFamily"), targetFamily);
      const decision = $("orchDecision");
      if (decision && targetFamily?.options) {
        const previous = decision.value;
        decision.replaceChildren(new Option("On", ""));
        for (const option of targetFamily.options) {
          if (option.value && !option.disabled && !/^auto$/i.test(option.value))
            decision.add(new Option("Off · " + option.textContent, option.value));
        }
        if (previous && !Array.from(decision.options).some(o => o.value === previous))
          decision.add(new Option("Off · unavailable", previous));
        decision.value = previous;
      }
      copySelectOptions($("composerModel"), targetModel);
      copySelectOptions($("composerEffort"), targetEffortSel);
      copySelectOptions($("composerAccess"), targetAccess);
      if (targetIcon && $("composerTargetIcon")) {
        targetIcon.innerHTML = $("composerTargetIcon").innerHTML;
      }
      if (targetLabel && $("composerTargetLabel")) {
        targetLabel.textContent = $("composerTargetLabel").textContent || "Auto";
      }
      if (targetEffort && $("composerTargetEffort")) {
        targetEffort.textContent = $("composerTargetEffort").textContent || "Auto";
      }
      if (voiceBtn && $("composerVoiceBtn")) {
        voiceBtn.setAttribute("aria-pressed", $("composerVoiceBtn").getAttribute("aria-pressed") || "false");
      }
    }
    window.__fwSyncOrchTargetFromComposer = syncOrchTargetFromOverview;
    // Settings can open before the first chat or target menu.
    syncOrchTargetFromOverview();

    function showTargetSheet(open, restoreFocus = true) {
      if (!targetSheet || !targetBtn) return;
      if (open) {
        if (!sheet.hidden) showSheet(false, false);
        closeTransientMenus();
        syncOrchTargetFromOverview();
      }
      targetSheet.hidden = !open;
      targetBtn.setAttribute("aria-expanded", String(open));
      if (open) {
        targetFamily?.focus();
      } else if (restoreFocus) {
        targetBtn.focus({ preventScroll: true });
      }
    }

    function renderOptions() {
      const on = getAskClarify();
      clarify.setAttribute("aria-checked", String(on));
      clarify.textContent = "Clarify: " + (on ? "ON" : "OFF");
      delegate.textContent = getDelegationSummary().pillText + " ▾";
      delegateMode.value = state.delegation.enabled ? state.delegation.mode : "off";
      syncStreamInput(delegateStreams, state.delegation.maxStreams);
      delegateAgents.value = state.delegation.agentCount;
      delegateStreams.disabled = delegateAgents.disabled = delegateMode.value === "off";
      sheet.querySelectorAll("[data-del-streams]").forEach(btn => { btn.disabled = delegateStreams.disabled; });
      syncOrchTargetFromOverview();
      syncSuggestVisibility();
    }

    function showSheet(open, restoreFocus = true) {
      if (open) {
        if (targetSheet && !targetSheet.hidden) showTargetSheet(false, false);
        closeTransientMenus();
      }
      sheet.hidden = !open;
      delegate.setAttribute("aria-expanded", String(open));
      if (open) {
        renderOptions();
        delegateMode.focus();
      } else if (restoreFocus) {
        delegate.focus({ preventScroll: true });
      }
    }

    function fitViewport() {
      const viewport = window.visualViewport;
      if (!viewport || !dialog.open) return;
      dialog.style.setProperty("--orch-viewport-height", viewport.height + "px");
      dialog.style.setProperty("--orch-viewport-top", viewport.offsetTop + "px");
    }

    function syncRoute() {
      if (location.hash === ORCH_PAGE.route) {
        if (!dialog.open) {
          syncOrchInlineDraft();
          renderOptions();
          closeTransientMenus();
          dialog.showModal();
          trigger.setAttribute("aria-expanded", "true");
          fitViewport();
          refreshOrchLiveStatus();
          jumpToLatest();
          back.focus({ preventScroll: true });
        }
      } else if (dialog.open) {
        showSheet(false, false);
        showTargetSheet(false, false);
        dialog.close();
        trigger.setAttribute("aria-expanded", "false");
        trigger.focus({ preventScroll: true });
      }
    }

    function openPage(sending = false) {
      if (pageEl && pageEl.classList.contains("is-docked-main")) {
        if (sending === true) {
          if (!isOrchVisible()) window.switchTab?.("chats");
          afterSendPaint(() => {
            if (!isOrchVisible()) return;
            renderOptions();
            refreshOrchLiveStatus();
          });
          return;
        }
        if (typeof window.switchTab === "function") window.switchTab("chats");
        renderOptions();
        refreshOrchLiveStatus();
        jumpToLatest();
        if (draft) draft.focus();
        return;
      }
      if (location.hash !== ORCH_PAGE.route) {
        history.pushState({ fwPrompter: true }, "", ORCH_PAGE.route);
      }
      syncRoute();
    }

    function closePage() {
      if (location.hash !== ORCH_PAGE.route) return;
      if (history.state?.fwPrompter) history.back();
      else {
        history.replaceState(history.state, "", location.pathname + location.search);
        syncRoute();
      }
    }

    function simulateReply() {
      if (getAskClarify() && !awaitingClarification) {
        awaitingClarification = true;
        addEntry("clarify", "Clarify", "What outcome should the demo team verify before calling this done?");
        return;
      }
      awaitingClarification = false;
      demoRunning = true;
      setOrchSendRunning(false);
      setStatus("Demo running", "running", "Demo model", "42%");
      if (state.delegation.enabled && state.delegation.mode !== "off") {
        addEntry("delegate", "Delegate", "Demo reviewer · queued · " + getDelegationSummary().dispatchText);
      }
      demoTimerId = window.setTimeout(() => {
        demoTimerId = null;
        addEntry("assistant", "Orchestrator", "Simulation complete. The demo recorded your goal and generated a sample run.");
        demoRunning = false;
        setStatus("Demo idle", "ok", "Demo model", "42%");
        setOrchSendRunning(false);
      }, ORCH_PAGE.demoReplyMs);
    }

    trigger.hidden = false;
    trigger.addEventListener("click", openPage);
    inline.readOnly = false;
    const expand = $("orchExpand");
    function expanded(on) {
      dialog.classList.toggle("is-expanded", on);
      expand.textContent = on ? "Dock" : "Expand";
      expand.setAttribute("aria-pressed", String(on));
    }
    expand.addEventListener("click", () => expanded(!dialog.classList.contains("is-expanded")));
    dialog.addEventListener("close", () => expanded(false));
    dialog.addEventListener("click", e => {
      if (e.target !== dialog || dialog.classList.contains("is-expanded")) return;
      const r = dialog.getBoundingClientRect();
      if (e.clientX < r.left || e.clientX >= r.right || e.clientY < r.top || e.clientY >= r.bottom) closePage();
    });
    back.addEventListener("click", closePage);
    function dismiss(event) {
      event.preventDefault();
      event.stopPropagation();
      if (targetSheet && !targetSheet.hidden) showTargetSheet(false);
      else if (!sheet.hidden) showSheet(false);
      else closePage();
    }
    dialog.addEventListener("cancel", dismiss);
    window.addEventListener("popstate", (ev) => {
      if (typeof window.__fwHandleMenuBack === "function" && window.__fwHandleMenuBack(ev)) return;
      syncRoute();
    });
    window.addEventListener("hashchange", syncRoute);
    window.visualViewport?.addEventListener("resize", fitViewport);
    window.visualViewport?.addEventListener("scroll", fitViewport);
    stream.addEventListener("scroll", () => { if (hasNew && atBottom()) jumpToLatest(); }, { passive: true });
    chip.addEventListener("click", () => {
      stream.focus({ preventScroll: true });
      jumpToLatest();
    });
    draft.addEventListener("input", (event) => {
      const turn = window.__fwWorkingTurn;
      if (turn?.pendingDraftSteer && (event.isTrusted || turn.pendingDraftSteer.text !== draft.value)) {
        delete turn.pendingDraftSteer;
      }
      inline.value = draft.value;
      updateGoalClarity();
      syncRunningComposerButtons();
    });
    draft.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && !event.shiftKey && !event.isComposing && event.keyCode !== 229) {
        event.preventDefault();
        if (!window.__fwCurrentT3?.() && (liveRunning() || demoRunning)) {
          if (draft.value.trim() || (state.attachments.length && !state.attachmentUploads)) form.requestSubmit();
          return;
        }
        if (!send.disabled) form.requestSubmit();
      }
    });
    // Stop only ever ends the turn of the thread on screen; other threads keep running.
    function handleStopRequest() {
      const turn = window.__fwWorkingTurn;
      try {
        window.dispatchEvent(new CustomEvent("fw:orch-turn-stopped", {
          detail: { threadKey: String(turn?.threadId || window.__fwActiveChatThreadId || "") }
        }));
      } catch (_) {}
      if (turn) {
        stopActivePrompt(turn);
      } else if (demoRunning) {
        if (demoTimerId) { window.clearTimeout(demoTimerId); demoTimerId = null; }
        demoRunning = false;
        setOrchSendRunning(false);
        addEntry("system", "Demo", "Prompt stopped.");
        setStatus("Stopped", "", "Demo model", "42%");
      }
    }
    send.addEventListener("click", () => {
      if (send.type === "submit" || send.classList.contains("is-steer")) return;
      handleStopRequest();
    });
    stopInlineBtn?.addEventListener("click", handleStopRequest);
    function selectedDestination() {
      const route = window.__fwPromptRouting;
      if (route?.projectMode !== "existing" || !route.existingProject || window.__fwSaveBacklogOn) return;
      const current = window.__fwActiveChatThreadId;
      if (current && current !== "main-console" && !window.FW_PROJECT_CREATE?.pendingChoice?.()) return;
      const project = window.FW_PROJECTS_API?.list?.().find(p => !p.archived && p.id === route.existingProject);
      const mainThreadId = project?.orchestrator_thread_id || project?.mainThreadId;
      return mainThreadId ? { ...project, mainThreadId } : null;
    }
    window.__fwSelectedDestination = selectedDestination;

    function isAdhocRoutingActive() {
      try {
        if (window.__fwSaveBacklogOn) return false;
        const destination = window.__fwSelectedDestination?.();
        if (destination !== undefined) return destination === null;
        const r = window.__fwPromptRouting;
        if (r && typeof r.adhocMode === "string") return r.adhocMode === "adhoc";
        const am = localStorage.getItem("fw_orch_adhoc_mode_v1") || "auto";
        return am === "adhoc";
      } catch (_) {
        return false;
      }
    }

    // Guards the window before a thread's turn starts (the thread-creation await), where a second
    // Send tap on the same thread would dispatch the prompt twice and duplicate the error bubble.
    // Other threads keep their own guard so a send in one never waits on another.
    const liveDispatchKeys = new Set();
    const _fwTurnKey = (threadId) => String(threadId || "") || "__main__";
    const _fwViewedTurnKey = () => _fwTurnKey(window.__fwActiveChatThreadId);
    async function dispatchLiveOrchPrompt(message, opts) {
      // Ad-Hoc sends spawn independent detached threads, so they never wait on (or block)
      // the main console's in-flight prompt.
      if (!opts?.targetThreadId && !opts?.sideChat && isAdhocRoutingActive()) return runLiveOrchPrompt(message, opts);
      const dispatchKey = _fwViewedTurnKey();
      if (liveDispatchKeys.has(dispatchKey)) return { ok: false, duplicate: true };
      liveDispatchKeys.add(dispatchKey);
      const release = () => { liveDispatchKeys.delete(dispatchKey); };
      try {
        return await runLiveOrchPrompt(message, Object.assign({}, opts, { onDispatched: release }));
      } finally {
        release();
      }
    }
    // Surfaces a detached Ad-Hoc thread in the sidebar without leaving the Main Console, so the
    // user can keep sending; on failure the prompt goes back into an empty composer.
    window.__fwShowDestination = (id, label) => {
      if (!id) return;
      const entry = addEntry("system", "Thread", "");
      const link = document.createElement("button");
      link.type = "button";
      link.className = "mini-btn";
      link.textContent = label;
      link.addEventListener("click", () => window.__fwLoadChatThread?.(id));
      entry.row.append(link);
      jumpToLatest();
    };
    function finishAdhocDispatch(result, promptText, canRestoreDraft) {
      if (result && result.ok && result.handled) {
        addEntry("system", "Fleet Watch", result.reply || "Done.");
        return result;
      }
      if (result && result.ok && (result.ad_hoc || result.detached)) {
        const ahThread = result.thread || {
          id: result.thread_id,
          prompt_preview: promptText,
          status: result.status || "unknown",
          provider: result.provider || "",
          model: result.model || ""
        };
        if (typeof window.__fwRegisterAdhocThread === "function") {
          window.__fwRegisterAdhocThread(ahThread, typeof getAskClarify === "function" && getAskClarify());
          window.__fwShowDestination?.(ahThread.id || result.thread_id, "Open new thread \u00b7 " + promptText.slice(0, 48));
        }
        if (!(typeof liveRunning === "function" ? liveRunning() : liveRunning)) setStatus("Ad-Hoc thread started", "ok", result.model || result.provider || "ad-hoc", "live");
        return result;
      }
      const errMsg = (result && result.error) || "request failed";
      addEntry("system", "Ad-Hoc", "Ad-Hoc thread not started: " + errMsg);
      const allowRestore = canRestoreDraft === undefined
        ? (!String(draft.value || "").trim() && !String(inline.value || "").trim() && !state.attachments.length && !(Number(state.attachmentUploads) > 0))
        : !!canRestoreDraft;
      if (allowRestore && !String(draft.value || "").trim() && !String(inline.value || "").trim()) {
        inline.value = promptText;
        draft.value = promptText;
        updateGoalClarity();
      }
      return result || { ok: false, error: errMsg };
    }
