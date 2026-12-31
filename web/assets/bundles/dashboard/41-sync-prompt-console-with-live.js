  function syncPromptConsoleWithLive(data) {
    if (!data) return;
    pcRenderSubagents(data);
    pcRenderThinking(data);
    const sig = pcComputeLiveSig(data);
    if (sig && sig !== promptConsoleState.lastLiveSig) {
      promptConsoleState.lastLiveSig = sig;
      const gq = data.gate_queue || {};
      const running = Array.isArray(gq.running) ? gq.running : [];
      const queued = Array.isArray(gq.queued) ? gq.queued : [];
      const gateTxt = running.length > 0
        ? ("CORE #" + running[0].pr + " running (" + queued.length + " queued)")
        : ("CORE idle (" + queued.length + " queued)");
      pcAppendLog("LIVE", "events", "Sync " + fmtClockShort(data.generated_at) + " · " + gateTxt + " · " + pcBuildLiveHeadroomText(data));
    }
  }

  function openPromptConsoleForSubmission(ctx) {
    const panel = $("promptConsolePanel");
    if (!panel) return;
    pcClearTimers();

    promptConsoleState.runId += 1;
    const myRunId = promptConsoleState.runId;
    promptConsoleState.open = true;
    promptConsoleState.startedAtMs = Date.now();
    promptConsoleState.finishedAtMs = 0;
    promptConsoleState.lastPrompt = ctx.prompt;
    promptConsoleState.lastEnv = ctx.env || "Local Host";
    promptConsoleState.lastSel = ctx.sel;
    promptConsoleState.lastHandled = !!(ctx.res && ctx.res.handled);
    promptConsoleState.lastChanges = (ctx.res && Array.isArray(ctx.res.changes)) ? ctx.res.changes.slice() : [];
    promptConsoleState.lastClarify = !!ctx.clarifyOn;
    promptConsoleState.lastDelSum = ctx.delSum;
    promptConsoleState.lastLiveSig = pcComputeLiveSig(liveData);
    promptConsoleState.entries = [];

    panel.classList.remove("is-hidden", "is-idle");
    if (minimizedMap["overview-prompt-console"]) {
      delete minimizedMap["overview-prompt-console"];
      saveMinimizedState();
      applyMinimizedState(document);
      document.dispatchEvent(new CustomEvent("fw-min-change", { detail: { id: "overview-prompt-console", minimized: false } }));
    }

    const logEl = $("promptConsoleLog");
    if (logEl) logEl.textContent = "";
    pcApplyFilter("all");

    const snip = $("pcPromptSnippet");
    if (snip) snip.textContent = ctx.prompt;

    pcSetPhase("ROUTING");
    pcRenderSubagents(liveData);
    pcRenderThinking(liveData);

    // Emit initial structured trace immediately across all filter categories
    pcAppendLog("ROUTE", "events", "Target " + promptConsoleState.lastEnv + " · " + ctx.sel.label + " · prompt: \"" + ctx.prompt + "\"");
    pcAppendLog("THINK", "thinking", "Evaluating pacing headroom (" + (pcBuildLiveHeadroomText(liveData) || "awaiting /v1/live") + ") · Clarify " + (ctx.clarifyOn ? "ON" : "OFF"));

    const d = liveData || {};
    const hooks = d.hooks || {};
    const gq = d.gate_queue || {};
    const running = Array.isArray(gq.running) ? gq.running : [];
    const queued = Array.isArray(gq.queued) ? gq.queued : [];

    pcAppendLog("SUBAGENT", "subagents", (promptConsoleState.lastHandled ? "UI Config Applier" : "Primary Router") + " bound to " + ctx.sel.resolvedModel + " · " + ctx.delSum.dispatchText);
    pcAppendLog("HOOK", "events", guardSummary(hooks));

    if (promptConsoleState.clockTimer) {
      fwStopInterval(promptConsoleState.clockTimer);
      promptConsoleState.clockTimer = null;
    }
    const PROMPT_CONSOLE_CLOCK_MS = 100;
    promptConsoleState.clockTimer = fwVisibleInterval(() => {
      if (promptConsoleState.runId !== myRunId) {
        fwStopInterval(promptConsoleState.clockTimer);
        promptConsoleState.clockTimer = null;
        return;
      }
      if (!document.hidden) pcUpdateElapsed();
    }, PROMPT_CONSOLE_CLOCK_MS);

    const scheduleStep = (delayMs, fn) => {
      const tid = window.setTimeout(() => {
        if (promptConsoleState.runId !== myRunId || !promptConsoleState.open) return;
        fn();
      }, delayMs);
      promptConsoleState.stepTimers.push(tid);
    };

    scheduleStep(220, () => {
      pcSetPhase("THINKING");
      pcAppendLog("THINK", "thinking", promptConsoleState.lastHandled
        ? ("Local UI command matched (" + promptConsoleState.lastChanges.join(" · ") + ") — applying live without remote write")
        : "No local UI command matched — telemetry preview ready; dispatch live tasks in T3 Code (:3773)");
    });

    scheduleStep(500, () => {
      pcSetPhase("SUBAGENTS");
      pcRenderSubagents(liveData);
      const liveGateMsg = running.length > 0
        ? ("Live CORE Gate #" + running[0].pr + " running on " + (running[0].runner_host || "local") + " · " + queued.length + " queued")
        : ("CORE Gate idle · " + queued.length + " queued · " + worktreeCountLabel(fwNormalizeWorktrees(d.worktrees)) + " worktrees");
      pcAppendLog("SUBAGENT", "subagents", liveGateMsg);
    });

    scheduleStep(820, () => {
      pcSetPhase("LIVE SYNC");
      pcAppendLog("LIVE", "events", "Telemetry synced (" + fmtClockShort(d.generated_at) + ") · " + (pcBuildLiveHeadroomText(d) || "live"));
    });

    scheduleStep(1100, () => {
      promptConsoleState.finishedAtMs = Date.now();
      if (promptConsoleState.clockTimer) {
        fwStopInterval(promptConsoleState.clockTimer);
        promptConsoleState.clockTimer = null;
      }
      pcSetPhase("READY");
      pcRenderSubagents(liveData);
      pcAppendLog("DONE", "events", promptConsoleState.lastHandled
        ? ("Applied live in " + ((promptConsoleState.finishedAtMs - promptConsoleState.startedAtMs) / 1000).toFixed(1) + "s — listening for /v1/live updates")
        : ("Console ready in " + ((promptConsoleState.finishedAtMs - promptConsoleState.startedAtMs) / 1000).toFixed(1) + "s — listening for /v1/live updates"));
    });
  }

  function initPromptConsoleUi() {
    $("orbitPromptInput")?.addEventListener("input", ({ currentTarget }) => {
      currentTarget.fwRevision = (currentTarget.fwRevision || 0) + 1;
      window.__fwSteerQueue?.render?.();
    });
    const copyBtn = $("pcCopyBtn");
    if (copyBtn) {
      copyBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        const text = promptConsoleState.entries
          .map((item) => "[" + item.ts + "] [" + item.tag + "] " + item.msg)
          .join("\n");
        if (!text) {
          showToast("Console log is empty");
          return;
        }
        if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          navigator.clipboard.writeText(text).then(
            () => showToast("Copied " + promptConsoleState.entries.length + " console lines"),
            () => showToast("Copy ready (" + promptConsoleState.entries.length + " lines)")
          );
        } else {
          showToast("Copied " + promptConsoleState.entries.length + " console lines");
        }
      });
    }

    const dismissBtn = $("pcDismissBtn");
    if (dismissBtn) {
      dismissBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        pcClearTimers();
        promptConsoleState.open = false;
        const panel = $("promptConsolePanel");
        if (panel) panel.classList.add("is-hidden");
        showToast("Execution console dismissed");
      });
    }

    const filterWrap = $("pcFilterChips");
    if (filterWrap) {
      filterWrap.addEventListener("click", (e) => {
        const btn = e.target.closest("[data-pc-filter]");
        if (!btn) return;
        e.stopPropagation();
        pcApplyFilter(btn.getAttribute("data-pc-filter"));
      });
    }
  }

  let activePromptAbort = null;
  // A live turn owns its abort controller, so stopping one thread never cancels another thread's request.
  function stopActivePrompt(turn) {
    if (turn?.requestInterrupt) {
      void turn.requestInterrupt();
      return true;
    }
    const controller = turn ? turn.abortController : activePromptAbort;
    if (!controller || (!turn && controller.ownerThread !== String(window.__fwActiveChatThreadId || ""))) return false;
    try { controller.abort(); } catch (_) {}
    if (!turn) activePromptAbort = null;
    return true;
  }

  window.fwSubmitProjectPrompt = (project, prompt, attachments) => project.mainThreadId?.startsWith("t3:")
    ? window.fwProjectOrchestrator.send(project.mainThreadId, prompt, attachments)
    : submitComposer(prompt, {
    project, attachments: [], history: [], skipNlRoute: true, skipEnsureThread: true
  });
  async function submitComposer(promptOverride, submitOpts) {
    const liveTurnFor = (promptId) => [...(window.__fwWorkingTurns?.values() ?? [])].find((turn) => turn.promptId === promptId) || null;
    const activePromptId = (submitOpts && submitOpts.promptId) || ("p_" + Date.now() + "_" + Math.random().toString(36).slice(2, 8));
    const ta = $("composerTextarea");
    const fromOrbit = typeof promptOverride === "string";
    // Project sends also pass a string override, but do not own the Orbit draft.
    const orbitInput = fromOrbit && !submitOpts?.skipEnsureThread ? $("orbitPromptInput") : null;
    const submittedRevision = orbitInput?.fwRevision;
    const clearSubmittedOrbit = () => {
      if (orbitInput && orbitInput === $("orbitPromptInput") && orbitInput.value === promptOverride
          && submittedRevision === orbitInput.fwRevision) orbitInput.value = "";
    };
    let prompt = (submitOpts?.livePrompt ?? submitOpts?.queuedPrompt ?? (fromOrbit ? promptOverride : ta.value)).trim();
    if (submitOpts?.sideChat && submitOpts.attachments?.length) {
      showToast("SideChat cannot send attachments. Send them from the main composer.");
      return { ok: false, error: "side_chat_attachments_unsupported" };
    }
    const sentAttachments = submitOpts?.sideChat ? [] : (submitOpts?.attachments ?? state.attachments.slice(0, 8));
    const destination = submitOpts?.skipEnsureThread ? undefined : window.__fwSelectedDestination?.();
    const t3 = !submitOpts?.skipEnsureThread && destination === undefined && window.__fwCurrentT3?.();
    if (!submitOpts?.skipEnsureThread && state.attachmentUploads) {
      showToast("Wait for the attachments to finish uploading");
      return { ok: false, error: "attachment_upload_pending" };
    }
    if (!prompt && !sentAttachments.length) {
      showToast("Describe what 'done' looks like first");
      return { ok: false, error: "empty_prompt" };
    }
    if (t3) {
      const ok = await sendT3Draft(t3, prompt, orbitInput ? [] : sentAttachments, !fromOrbit && ta ? [ta] : [],
        undefined, orbitInput);
      return { ok, handled: true };
    }
    if (!prompt) prompt = "Review the attached files.";
    if (!(submitOpts && submitOpts.skipNlRoute) && typeof window.__fwHandleNlModelRoute === "function") {
      const routed = window.__fwHandleNlModelRoute(prompt);
      if (routed && routed.matched) {
        if (!routed.trailingPrompt) {
          if (fromOrbit) clearSubmittedOrbit();
          else if (ta) { ta.value = ""; updateGoalClarity(); }
          return { ok: true, handled: true, reply: routed.target.toastText, model: routed.target.model, provider: routed.target.apiProvider };
        }
        prompt = routed.trailingPrompt;
      }
    }
    if ((!fromOrbit || destination !== undefined) &&
        !submitOpts?.skipEnsureThread && !/^\/(ui|cmd)\b/i.test(prompt) && window.__fwOrchDispatchPrompt) {
      const result = await window.__fwOrchDispatchPrompt?.(prompt, {
        overview: true, fromOrbit, skipNlRoute: true, promptId: activePromptId, attachments: sentAttachments
      });
      if (fromOrbit && result?.ok) clearSubmittedOrbit();
      return result;
    }
    let project = submitOpts?.project;
    let stayTargetId = String(submitOpts?.targetThreadId || project?.mainThreadId || "");
    if (!submitOpts?.skipEnsureThread) {
      try { project = await window.FW_PROJECT_CREATE?.preparePrompt?.(prompt); }
      catch (err) { return { ok: false, error: err.message }; }
    }
    if (!project && !(submitOpts && submitOpts.skipEnsureThread) && typeof window.__fwEnsureConversationThread === "function") {
      try {
        const target = await window.__fwEnsureConversationThread(prompt, undefined, undefined, sentAttachments.length > 0);
        if (target?.routedToSideChat) {
          if (fromOrbit) clearSubmittedOrbit();
          else if (ta?.value.trim() === prompt) ta.value = "";
          updateGoalClarity();
          return { ok: true, handled: true, ...target };
        }
        if (target?.threadId) stayTargetId = String(target.threadId || "");
      } catch (err) {
        return { ok: false, error: err.message };
      }
    }

    const isExplicitUiCmd = /^\/(ui|cmd)\b/i.test(prompt);
    const res = isExplicitUiCmd
      ? applyCustomCommand(prompt.replace(/^\/(ui|cmd)\s*/i, ""))
      : { handled: false, changes: [] };
    const ownsView = () => !stayTargetId || stayTargetId === String(window.__fwActiveChatThreadId || "");
    const out = $("composerOutput");
    const env = $("composerEnv").value;
    if (!submitOpts?.adhoc) {
      project ??= window.FW_PROJECTS_API?.forThread?.(stayTargetId || window.__fwActiveChatThreadId);
    }
    if (submitOpts?.followUp && project?.mainThreadId && project.mainThreadId !== stayTargetId) {
      return { ok: false, error: "Project thread changed. Review the queued prompt." };
    }
    let sel = project?.target ? { ...project.target, resolvedModel: project.target.model }
      : project?.mainThreadId ? { provider: "Auto", model: "Auto", effort: "Auto" } : resolveComposerSelection();
    const direct = $("orchDecision")?.value;
    if (direct && /^auto$/i.test(sel.provider) && (submitOpts?.livePrompt || submitOpts?.adhoc)) {
      if (!Array.from($("composerFamily").options).some(o => !o.disabled && o.value === direct))
        return { ok: false, error: "Choose an available direct provider or turn the decision engine on." };
      sel = { ...sel, provider: direct, family: direct, model: "Auto", resolvedModel: "", routed: null };
    }
    const clarifyOn = getAskClarify();
    const delSum = getDelegationSummary();

    if (ownsView()) out.classList.add("is-open");
    if (res.handled) {
      $("composerOutputMeta").textContent = "Fleet Watch Config · Applied Live";
      $("composerOutputBody").textContent = "Updated live state: " + res.changes.join(" · ") + ".";
      showToast("Applied: " + res.changes[0]);
      openPromptConsoleForSubmission({ prompt, env, sel, res, clarifyOn, delSum });
    } else if (ownsView()) {
      $("composerOutputMeta").textContent = "Live Prompter · Running (" + (sel.resolvedModel || sel.provider || "Auto") + ")…";
      $("composerOutputBody").textContent = "Dispatching prompt to local live backend…";
      showToast("Sending prompt…");
      const openConsole = () => openPromptConsoleForSubmission({ prompt, env, sel, res, clarifyOn, delSum });
      if (submitOpts?.afterSendPaint) {
        submitOpts.afterSendPaint?.(() => {
          if (ownsView() && (window.__fwActivePromptId === activePromptId || liveTurnFor(activePromptId))) openConsole();
        });
      } else openConsole();
    }

    if (fromOrbit) {
      const orbRec = $("orbitPromptReceipt");
      const orbRecTxt = $("orbitPromptReceiptText");
      if (orbRec && orbRecTxt) {
        orbRecTxt.textContent = $("composerOutputMeta").textContent + " — " + $("composerOutputBody").textContent;
        orbRec.classList.add("is-open");
      }
      clearSubmittedOrbit();
    } else if (!submitOpts?.livePrompt && !submitOpts?.queuedPrompt) {
      ta.value = "";
      updateGoalClarity();
    }

    if (res.handled) {
      return { ok: true, handled: true, reply: $("composerOutputBody").textContent, model: "ui-command" };
    }

    const adhocDispatch = Boolean(submitOpts && submitOpts.adhoc);
    const replyThreadId = adhocDispatch ? null : project?.mainThreadId || stayTargetId || window.__fwActiveChatThreadId;
    let routedProject;
    const sendBtn = adhocDispatch ? null : $("composerSendBtn");
    const liveTurn = adhocDispatch ? null : liveTurnFor(activePromptId);
    const ac = liveTurn?.abortController || new AbortController();
    function stoppedResult() {
      if (ownsView()) {
        $("composerOutputMeta").textContent = "Live Prompter · Stopped";
        $("composerOutputBody").textContent = "Stopped by user.";
        showToast("Prompt stopped");
      }
      if (typeof pcAppendLog === "function") pcAppendLog("INFO", "events", "Live prompt stopped by user");
      return { ok: false, aborted: true, error: "stopped" };
    }
    if (!adhocDispatch && !liveTurn) {
      ac.ownerThread = String(replyThreadId || "");
      activePromptAbort = ac;
    }
    if (sendBtn && ownsView()) {
      sendBtn.disabled = false;
      sendBtn.classList.add("is-stop");
      sendBtn.setAttribute("aria-label", "Stop prompt");
      sendBtn.innerHTML = '<span>■</span><span>Stop</span>';
    }
