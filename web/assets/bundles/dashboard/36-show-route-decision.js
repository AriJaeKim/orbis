      async function pollLiveWorkActivity() {
        if (tracePollInFlight || window.fwDemoActive?.() || window.FW_DEMO) return;
        tracePollInFlight = true;
        try {
          const tracePoll = pollPromptTrace().catch(() => null);
          const activeTid = threadId || chatPromptId || "";
          const statusUrl = "/v1/status" + (activeTid ? "?prompt=" + encodeURIComponent(activeTid) : "");
          const isSlowLink = typeof window.__fwIsSlowConnection === "function" && window.__fwIsSlowConnection();
          const nowMs = Date.now();
          const shouldPollLive = !isSlowLink && (nowMs - lastWorkLivePollMs >= WORK_ACTIVITY_LIVE_INTERVAL_MS);
          if (shouldPollLive) lastWorkLivePollMs = nowMs;
          const [statusRes] = await Promise.all([
            fetch(statusUrl, { cache: "no-store", signal: AbortSignal.timeout(4000) }).catch(() => null),
            tracePoll
          ]);
          const statusData = statusRes && statusRes.ok ? await statusRes.json().catch(() => null) : null;
          const liveDataSnap = shouldPollLive ? window.__fwLiveSnapshot : null;

          if (!current()) return;
          if (statusData && activeTid && activeTid === window.__fwActiveChatThreadId) window.chatContext?.update(promptId, statusData);
          if (statusData) {
            window.__fwLastOrchStatus = statusData;
            window.__fwMarkLiveHeartbeat?.();
          }
          if (typeof window.__fwPollPendingSecrets === "function") {
            try { window.__fwPollPendingSecrets(); } catch (_) {}
          }
          if (liveDataSnap) {
            if (typeof window.__fwRefreshOrchPipeline === "function") {
              try { window.__fwRefreshOrchPipeline(); } catch (_) {}
            }
            if (window.__fwOrbit && typeof window.__fwOrbit.updateLive === "function") {
              try { window.__fwOrbit.updateLive(liveDataSnap); } catch (_) {}
            }
          }

          const pollThreadId = threadId || (statusData && (statusData.thread_id || statusData.active_thread_id || statusData.prompt_id))
            || (liveDataSnap && liveDataSnap.prompt_trace && liveDataSnap.prompt_trace.thread_id)
            || window.__fwActiveChatThreadId
            || chatPromptId
            || "";

          let threadOut = null;
          if (pollThreadId) {
            const toRes = await fwReadThread(pollThreadId, true).catch(() => null);
            if (toRes && toRes.ok) threadOut = await toRes.json().catch(() => null);
          }

          if (!current()) return;

          const liveInfo = getLiveRoutingTelemetry(turn);
          const stModel = statusData && (statusData.model || statusData.active_model || "");
          const stProv = statusData && (statusData.provider || statusData.active_provider || "");
          const executedLabel = turn.route && fwResolvedRouteLabel(turn.route.provider, turn.route.model, liveInfo.isAuto, turn.route.effort);
          const effectiveModel = executedLabel || (statusData?.prompt_id === promptId &&
            [stProv, stModel, statusData?.effort].filter(Boolean).join(" · ")) || "Awaiting route";
          function setWorkText(node, value) {
            if (node.textContent !== value) node.textContent = value;
          }
          setWorkText(cModel, effectiveModel);
          setWorkText(cRoute, liveInfo.routeChip);
          setWorkText(cScope, liveInfo.scopeChip + " · " + liveInfo.extraChip);

          if (statusData) {
            const connLabel = statusData.connected === false ? "Offline" : "Connected";
            const ctxLabel = Number.isFinite(statusData.context_pct) ? (" · Ctx " + statusData.context_pct + "%") : "";
            setWorkText(cLiveStatus, connLabel + ctxLabel);
          } else {
            setWorkText(cLiveStatus, "Polling live…");
          }

          // Build real Thinking / Phase / Telemetry lines
          const thinkingLines = [];
          const phaseStr = executionPhase || (statusData && (statusData.phase || statusData.stage || statusData.status_text))
            || (liveDataSnap && liveDataSnap.prompt_trace && liveDataSnap.prompt_trace.phase)
            || (statusData && statusData.connected ? "Executing" : "Routing");
          setWorkText(phaseBadge, String(phaseStr).slice(0, 28));

          const rawThinking = (statusData && (statusData.thinking || statusData.reasoning || statusData.partial_output || statusData.output)) || "";
          if (rawThinking && String(rawThinking).trim()) {
            thinkingLines.push(String(rawThinking).trim());
          }
          if (statusData && statusData.status_text && !thinkingLines.includes(String(statusData.status_text))) {
            thinkingLines.push("Phase: " + String(statusData.status_text));
          }
          if (threadOut && threadOut.ok) {
            const msgs = Array.isArray(threadOut.messages) ? threadOut.messages : [];
            const lastMsg = msgs.length ? msgs[msgs.length - 1] : null;
            if (lastMsg && lastMsg.role !== "user" && (lastMsg.content || lastMsg.text)) {
              const snippet = String(lastMsg.content || lastMsg.text).trim().slice(-320);
              if (snippet && !thinkingLines.some((l) => l.includes(snippet.slice(0, 40)))) {
                thinkingLines.push("Thread output (" + (threadOut.title || pollThreadId) + "): " + snippet);
              }
            } else if (threadOut.summary) {
              thinkingLines.push("Thread (" + (threadOut.title || pollThreadId) + "): " + String(threadOut.summary).trim());
            }
          }
          const tt = Array.isArray(liveDataSnap && liveDataSnap.thinking_traces) ? liveDataSnap.thinking_traces : [];
          tt.slice(0, 3).forEach((t) => {
            const txt = String((t && (t.summary || t.thought || t.stage || t.tool)) || "").trim();
            if (txt && !thinkingLines.some((l) => l.includes(txt.slice(0, 32)))) {
              thinkingLines.push((t.agent ? ("[" + t.agent + "] ") : "") + txt);
            }
          });
          if (!thinkingLines.length) {
            thinkingLines.push(
              "Provider / Model: " + effectiveModel,
              liveInfo.routeChip + " · " + liveInfo.scopeChip + " · " + liveInfo.extraChip,
              "Telemetry: " + cLiveStatus.textContent + (pollThreadId ? (" · Thread " + pollThreadId) : "")
            );
          }

          setWorkText(thinkBody, thinkingLines.join("\n"));
          if (!traceEvents.length && threadOut?.ok) fwRecentWork(wrap, threadOut);

          // Build real Tasks & Tools checklist
          const tasks = [];
          const seenLabels = new Set();
          const pushTask = (label, detail, st, background = false) => {
            const clean = String(label || "").trim();
            if (!clean || seenLabels.has(clean.toLowerCase())) return;
            seenLabels.add(clean.toLowerCase());
            tasks.push({ label: clean, detail: String(detail || "").trim(), status: st || "active", background });
          };

          const ptSteps = liveDataSnap && liveDataSnap.prompt_trace && Array.isArray(liveDataSnap.prompt_trace.steps)
            ? liveDataSnap.prompt_trace.steps
            : [];
          ptSteps.forEach((s) => {
            if (s && s.stage) pushTask(s.stage, s.detail || "", s.status === "running" ? "active" : (s.status || "done"));
          });

          const stTasks = statusData && Array.isArray(statusData.tasks) ? statusData.tasks
            : (statusData && Array.isArray(statusData.tools) ? statusData.tools : []);
          stTasks.forEach((t) => {
            if (typeof t === "string") pushTask(t, "", "active");
            else if (t && (t.title || t.name || t.tool || t.label)) {
              pushTask(t.title || t.name || t.tool || t.label, t.detail || t.model || "", t.status || "active");
            }
          });

          tt.slice(0, 4).forEach((t) => {
            const label = String((t && (t.tool || t.stage || t.summary)) || "").trim();
            if (label) pushTask(label.slice(0, 54), t.agent || "", t.status === "running" ? "active" : "done");
          });

          if (!tasks.length) {
            pushTask("Prompt intake & routing", liveInfo.routeChip.replace(/^Route:\s*/i, ""), "done");
            pushTask("Model execution (" + effectiveModel + ")", String(phaseStr), "active");
          }

          // A detached turn keeps polling while the user views another thread.
          const belongsToTurn = row => turn.threadId && row?.parent_thread_id === turn.threadId;
          const subSnap = window.__fwOrchSubagents;
          if (subSnap && Array.isArray(subSnap.subs)) {
            subSnap.subs.filter(s => belongsToTurn(s) && s.status === "running").slice(0, 4).forEach((s) => {
              pushTask("Subagent: " + (s.title || s.thread_id), [s.provider, s.model].filter(Boolean).join(" · ") || "running", "active", true);
            });
          }
          const gqRun = liveDataSnap && liveDataSnap.gate_queue && Array.isArray(liveDataSnap.gate_queue.running)
            ? liveDataSnap.gate_queue.running
            : (window.liveData && window.liveData.gate_queue && Array.isArray(window.liveData.gate_queue.running) ? window.liveData.gate_queue.running : []);
          gqRun.filter(belongsToTurn).slice(0, 2).forEach((r) => {
            pushTask("CORE Gate PR #" + r.pr, r.head_short || (r.slot || "core"), "active", true);
          });

          renderTasksList(tasks);

          const curElapsed = fmtTraceDuration(Date.now() - fwWorkStartedAt);
          latestWorkSnapshot = {
            ...latestWorkSnapshot,
            promptId: promptId || "",
            startedAt: fwWorkStartedAt,
            elapsedText: curElapsed,
            modelChip: effectiveModel,
            routedFromAuto: !!liveInfo.isAuto,
            routeChip: liveInfo.routeChip,
            scopeChip: liveInfo.scopeChip + " · " + liveInfo.extraChip,
            phase: String(phaseStr),
            traceEvents,
            thinkingLines,
            tasks
          };
          try {
            if (fwStoreOwner === turn) window.dispatchEvent(new CustomEvent("fw:orch-poll-snapshot", {
              detail: {
                promptId: promptId || "",
                prompt: window.__fwLastPromptText || "",
                startedAt: fwWorkStartedAt,
                elapsedText: curElapsed,
                model: effectiveModel,
                provider: stProv || "",
                modelName: stModel || "",
                phase: String(phaseStr),
                statusData,
                liveData: liveDataSnap,
                thinkingLines,
                tasks,
                traceEvents
              }
            }));
          } catch (_) {}
          if (wrap.isConnected && stream && (stream.scrollHeight - stream.clientHeight - stream.scrollTop <= ORCH_PAGE.bottomGap + 48)) {
            if (stream.scrollHeight > stream.clientHeight + stream.scrollTop + 1) stream.scrollTop = stream.scrollHeight;
          }
        } catch (_) {
        } finally {
          tracePollInFlight = false;
        }
      }
      pollLiveWorkActivity();
      if (turn.timerId) {
        fwStopInterval(turn.timerId);
        turn.timerId = 0;
      }
      const WORK_ACTIVITY_TICK_MS = 1000;
      turn.timerId = fwVisibleInterval(() => {
        if (!current()) return;
        const el = wrap;
        const elapsed = fmtTraceDuration(Date.now() - fwWorkStartedAt);
        const tm = el.querySelector(".fw-work-timer");
        if (tm) tm.textContent = elapsed;
        if (latestWorkSnapshot) latestWorkSnapshot.elapsedText = elapsed;
        if (!document.hidden) pollLiveWorkActivity();
      }, WORK_ACTIVITY_TICK_MS);
    }

    function showRouteDecision(text) {
      for (const id of ["orchDecisionResult", "orchDecisionAnnouncement"]) {
        const output = $(id);
        if (output) output.textContent = text;
      }
    }

    function syncRunningComposerButtons() {
      const t3 = window.__fwCurrentT3?.();
      const stopping = liveRunning() || demoRunning;
      if (t3 || !stopping) {
        send.classList.remove("is-stop", "is-steer");
        send.type = "submit";
        send.setAttribute("aria-label", "Send prompt");
        send.title = "Send prompt";
        send.innerHTML = "↑";
        send.disabled = Boolean(state.attachmentUploads) || (!draft.value.trim() && !state.attachments.length);
        if (stopInlineBtn) stopInlineBtn.hidden = true;
        return;
      }
      const hasAttachments = Boolean(window.__fwHasComposerAttachments?.());
      const attachmentsUploading = Boolean(state.attachmentUploads);
      const hasSendableContent = Boolean(draft.value.trim()) || hasAttachments;
      if (hasSendableContent) {
        const queueMode = typeof window.__fwSteerQueueMode === "function" && window.__fwSteerQueueMode() === "queue";
        send.classList.remove("is-stop");
        send.classList.add("is-steer");
        send.type = "submit";
        send.setAttribute("aria-label", queueMode ? "Queue follow-up" : "Steer active turn");
        send.title = queueMode ? "Queue follow-up (Enter)" : "Steer active turn (Enter)";
        send.innerHTML = queueMode ? "+" : "↪";
        send.disabled = attachmentsUploading;
        if (stopInlineBtn) stopInlineBtn.hidden = false;
      } else {
        send.classList.remove("is-steer");
        send.classList.add("is-stop");
        send.type = "button";
        send.setAttribute("aria-label", "Stop prompt");
        send.title = "Stop active prompt";
        send.innerHTML = "■";
        send.disabled = false;
        if (stopInlineBtn) stopInlineBtn.hidden = true;
      }
      window.__fwSteerQueue?.render?.();
    }

    // `threadId` names the thread whose turn starts or ends; the demo has no turn and uses the viewed thread.
    function setOrchSendRunning(running, promptId, threadId = window.__fwActiveChatThreadId) {
      const key = fwTurnKey(threadId);
      if (running) {
        fwBeginTurn(threadId, promptId, new AbortController());
        try {
          window.dispatchEvent(new CustomEvent("fw:orch-turn-started", {
            detail: { promptId, threadKey: String(threadId || "") }
          }));
        } catch (_) {}
      }
      syncRunningComposerButtons();
      if (running) {
        afterSendPaint(() => {
          if (fwWorkingTurns.get(key)?.promptId === promptId) syncOrchWorkingBubble(true, promptId, threadId);
        });
      } else if (promptId) {
        syncOrchWorkingBubble(false, promptId, threadId);
      } else {
        syncOrchWorkingBubble(demoRunning, undefined, threadId);
      }
    }

    window.__fwSyncComposerButtons = syncRunningComposerButtons;
    function updateSend() {
      syncRunningComposerButtons();
    }

    syncOrchInlineDraft = () => {
      if (draft.value !== inline.value) draft.value = inline.value;
      try {
        if (inline.value) sessionStorage.setItem(ORCH_PAGE.draftKey, inline.value);
        else sessionStorage.removeItem(ORCH_PAGE.draftKey);
      } catch (_) {}
      updateSend();
    };

    try { inline.value = sessionStorage.getItem(ORCH_PAGE.draftKey) ?? inline.value; } catch (_) {}
    updateGoalClarity();

    // A microtask would still run before paint. Let the browser present the turn first.
    function afterSendPaint(work) {
      window.requestAnimationFrame(() => setTimeout(work, 0));
    }

    function atBottom() {
      return stream.scrollHeight - stream.clientHeight - stream.scrollTop <= ORCH_PAGE.bottomGap;
    }

    function jumpToLatest() {
      stream.scrollTop = stream.scrollHeight;
      hasNew = false;
      chip.hidden = true;
    }

    function createChatEntry(stream, kind, label, message, meta, history) {
      const row = document.createElement("article");
      row.className = "orch-entry";
      row.dataset.kind = kind;
      row.dataset.rawMessage = String(message || "");
      if (kind === "assistant") row.dataset.replyId = meta?.message_id ?? "";
      const heading = document.createElement("strong");
      heading.textContent = label;
      let activityEl = null;
      let ragTraceEl = null;
      const inMainConsole = history ? history.main : !window.__fwActiveChatThreadId || window.__fwActiveChatThreadId === "main-console";
      if (kind === "assistant" || history?.activityOnly) {
        if (inMainConsole) row.dataset.editorial = "1";
        const turnSnapshot = meta?.snapshot || null;
        if (!inMainConsole || history) {
          const snapRag = turnSnapshot && turnSnapshot.ragTrace ? turnSnapshot.ragTrace : null;
          const snapRagCtx = turnSnapshot && turnSnapshot.ragContextPreview ? turnSnapshot.ragContextPreview : null;
          const turnRag = (meta && (meta.rag_trace || meta.rag)) || snapRag;
          const turnRagCtx = (meta && meta.rag_context_preview) || snapRagCtx;
          if (turnRag && typeof window.fwCreateRagTraceCard === "function") {
            ragTraceEl = window.fwCreateRagTraceCard(turnRag, turnRagCtx);
          }
        }
        activityEl = createReplyActivityDetails(turnSnapshot, meta);
      }
      const body = document.createElement("div");
      body.className = "fw-md";
      if (history?.wake) {
        body.innerHTML = history.wake;
      } else if (typeof window.fwRenderRichText === "function") {
        window.fwRenderRichText(body, message);
      } else {
        body.textContent = message;
      }
      if (history && kind === "user") window.fwThreadMedia?.appendMetadataUploads?.(body, meta);
      const foot = document.createElement("div");
      foot.className = "fw-md-foot";
      const copyBtn = document.createElement("button");
      copyBtn.type = "button";
      copyBtn.className = "fw-md-copy";
      copyBtn.textContent = "Copy";
      if (!stream.__fwDelegatedCopyBound) {
        stream.__fwDelegatedCopyBound = true;
        stream.addEventListener("click", (ev) => {
          const btn = ev.target && ev.target.closest ? ev.target.closest(".fw-md-copy") : null;
          if (!btn || !stream.contains(btn)) return;
          const entry = btn.closest(".orch-entry");
          const raw = entry && typeof entry.dataset.rawMessage === "string" ? entry.dataset.rawMessage : "";
          navigator.clipboard?.writeText(raw).then(() => {
            btn.textContent = "Copied";
            setTimeout(() => { btn.textContent = "Copy"; }, COPY_FEEDBACK_DURATION_MS);
          }).catch(() => {});
        });
      }
      const stamp = history ? window.fwThreadTranscript.time(meta.created_at ?? meta.timestamp) : Date.now();
      foot.append(copyBtn);
      if (Number.isFinite(stamp)) {
        const ts = document.createElement("span");
        ts.className = "fw-md-ts";
        const clock = history?.clock ?? {};
        clock.formatter ??= new Intl.DateTimeFormat([], { hour: "numeric", minute: "2-digit" });
        ts.textContent = clock.formatter.format(stamp);
        foot.append(ts);
      }
      const provModel = history ? (kind === "assistant" && window.fwChatExecution?.label(meta))
        : meta && (meta.provider || meta.model)
        ? [meta.provider, meta.model].filter(Boolean).join(" · ")
        : (kind !== "user" && label && label !== "You" ? label : "");
      if (provModel) {
        const usageRow = document.createElement("div");
        usageRow.className = "fw-md-usage-row";
        const badge = document.createElement("span");
        badge.className = "tag mono fw-md-usage";
        badge.textContent = window.fwChatExecution?.label(meta) || provModel;
        usageRow.append(badge);
        foot.append(usageRow);
      }
      const rowParts = [heading];
      if (ragTraceEl) rowParts.push(ragTraceEl);
      if (activityEl) rowParts.push(activityEl);
      if (!history?.activityOnly) rowParts.push(body, foot);
      row.append(...rowParts);
      return row;
    }
    window.__fwCreateChatEntry = createChatEntry;

