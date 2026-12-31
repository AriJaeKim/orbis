    // Steer the running turn via POST /v1/prompt/steer. The CLI reads steers between turns,
    // so any steer the turn could not read is returned to the follow-up queue, never dropped.
    function steerActiveTurn(message, queuedId, opts) {
      const requestId = queuedId || ("steer_" + Date.now() + "_" + Math.random().toString(36).slice(2));
      const text = String(message || "").trim();
      if (!text) return false;
      const steerTime = new Date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
      const active = window.__fwActiveChatThreadId;
      const mapped = window.__fwWorkingTurns?.get(_fwViewedTurnKey());
      const fallback = mapped ? null : window.__fwWorkingTurn;
      const threadKey = String(active === undefined ? fallback?.threadId || "" : active || "");
      const turn = mapped || (String(fallback?.threadId || "") === threadKey ? fallback : null);
      const promptId = turn?.promptId || "";
      if (queuedId && !promptId && !demo) return false;
      const steerEntry = addEntry("user", "You", text, {
        isSteer: true,
        steerState: STEER_STATE_WAITING,
        steerTime,
        insertBeforeWorking: true
      });
      const setSteerState = (label) => {
        if (steerEntry && steerEntry.steerStateEl) steerEntry.steerStateEl.textContent = label;
      };
      const sq = window.__fwSteerQueue;
      const intent = sq?.rememberSteer?.(promptId, threadKey, requestId);
      const keepAsFollowUp = (label, steerId) => {
        setSteerState(label);
        if (steerId) sq?.addLateSteer(promptId, threadKey, text, steerId, undefined, requestId);
        else sq?.addFollowUp(threadKey, text, { recovered: true, intent });
      };
      if (demo) return true;
      if (!promptId) {
        keepAsFollowUp(STEER_STATE_UNSENT, "");
        return true;
      }
      // The words are back in the composer or queue, so the bubble must not look sent.
      const revert = (label) => {
        setSteerState(label);
        steerEntry?.row?.remove?.();
        window.showToast?.("Steer failed · " + label);
      };
      const uncertain = () => {
        setSteerState("Delivery unknown · check the thread before retrying");
        window.showToast?.("Delivery unknown · check the thread before retrying");
        sq?.trackSteer(promptId, threadKey, requestId);
      };
      return fetch("/v1/prompt/steer", {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ prompt_id: promptId, message: text, requestId })
      }).then(async (resp) => {
        const data = await resp?.json?.().catch(() => null);
        const steer = data?.steer;
        if (steer && !sq?.matchesReceipt?.(data, promptId, requestId)) return uncertain();
        if (!resp?.ok || data?.ok !== true || !steer) {
          const stopped = resp?.status === 503 && ["estop_active", "estop_unavailable"].includes(data?.error?.code);
          const rolledBack = stopped || (resp?.status === 503 && data?.error?.code === "steer_store_unavailable");
          if (rolledBack || resp?.status === 409 || resp?.status === 413) {
            const retainedInComposer = typeof opts?.onRetainDraft === "function" || !queuedId;
            revert(stopped
              ? (data.error.code === "estop_active" ? "emergency stop is on" : "could not check the emergency stop") + " · kept in " + (retainedInComposer ? "composer" : "queue")
              : resp.status === 413
              ? (retainedInComposer ? "not delivered · message too large · kept in composer" : "Not sent · message too large")
              : (retainedInComposer ? "not delivered · kept in composer" : STEER_STATE_UNSENT));
            if (typeof opts?.onRetainDraft === "function") {
              opts.onRetainDraft(resp.status);
            } else if (!queuedId) {
              if (typeof draft !== "undefined" && draft && !draft.value.trim()) draft.value = text;
              if (typeof inline !== "undefined" && inline && !inline.value.trim()) inline.value = text;
              if (typeof updateGoalClarity === "function") updateGoalClarity();
              if (typeof syncRunningComposerButtons === "function") syncRunningComposerButtons();
            }
          } else if ([400, 403, 404, 422, 429].includes(resp?.status)) {
            if (!queuedId) keepAsFollowUp(STEER_STATE_UNSENT, "");
            revert(STEER_STATE_UNSENT);
          } else uncertain();
          return false;
        }
        if (turn?.acceptedSteers?.has(steer.id)) {
          setSteerState("Steered");
          if (sq) sq.trackSteer(promptId, threadKey, steer.id);
          return true;
        }
        if (data.delivery === "next_turn") {
          keepAsFollowUp(STEER_STATE_FOLLOW_UP, steer.id);
          return true;
        }
        // The daemon reports what happened. "steered" means the running turn took the message.
        const delivered = { steered: "Steered", queued: "Queued · waiting to be read" }[data.delivered_mode];
        if (delivered) setSteerState(delivered);
        if (turn) (turn.steerLabels ??= new Map()).set(steer.id, setSteerState);
        if (sq) sq.trackSteer(promptId, threadKey, steer.id);
        return true;
      }).catch(uncertain);
    }
    window.__fwOrchSteer = (message, queuedId) => queuedId
      ? steerActiveTurn(message, queuedId)
      : steerComposerDraft(message);

    // The composer stays editable until the daemon answers. Only its original turn
    // and unchanged draft may clear it, even after a switch or a second Enter.
    async function steerComposerDraft(message) {
      const turn = window.__fwWorkingTurn;
      const thread = window.__fwActiveChatThreadId;
      const submitted = draft.value;
      const destination = window.__fwSelectedDestination?.();
      const finishChoice = window.FW_PROJECT_CREATE?.pendingChoice?.();
      if (turn?.pendingDraftSteer?.text === submitted) return;
      const intent = { text: submitted };
      if (turn) turn.pendingDraftSteer = intent;
      let retain = false;
      try {
        const accepted = await steerActiveTurn(message, undefined, { onRetainDraft: () => { retain = true; } });
        const currentTurn = window.__fwWorkingTurn;
        const currentDestination = window.__fwSelectedDestination?.();
        const sameChoice = finishChoice === window.FW_PROJECT_CREATE?.pendingChoice?.()
          && destination?.id === currentDestination?.id && destination?.mainThreadId === currentDestination?.mainThreadId;
        if (accepted && destination && sameChoice) finishChoice?.();
        if (!retain && sameChoice && draft.value === submitted && window.__fwActiveChatThreadId === thread
            && (!turn || turn.pendingDraftSteer === intent) && (!currentTurn || currentTurn === turn)
            && !window.__fwCurrentT3?.()) {
          draft.value = inline.value = "";
          updateGoalClarity();
          syncRunningComposerButtons();
        }
        return accepted;
      } finally {
        if (turn?.pendingDraftSteer === intent) delete turn.pendingDraftSteer;
      }
    }

    window.__fwSendT3 = (mode) => {
      const t3 = window.__fwCurrentT3?.();
      if (!t3) return false;
      if (state.attachmentUploads) {
        showToast("Wait for the attachments to finish uploading");
        return false;
      }
      return sendT3Draft(t3, draft.value.trim(), undefined, [draft, inline], mode);
    };

    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      let message = draft.value.trim();
      if (state.attachmentUploads) {
        showToast("Wait for the attachments to finish uploading");
        return;
      }
      const destination = window.__fwSelectedDestination?.();
      const t3 = destination === undefined && window.__fwCurrentT3?.();
      if (t3) {
        await sendT3Draft(t3, message, undefined, [draft, inline]);
        return;
      }
      // With Ad-Hoc on, a send while a prompt runs starts its own thread instead of steering it.
      const isLiveRunningHere = typeof liveRunning === "function" ? liveRunning() : Boolean(liveRunning);
      const adhocWhileRunning = isLiveRunningHere && !demo && isAdhocRoutingActive();
      const steerHere = !destination || (destination.mainThreadId === window.__fwActiveChatThreadId
        && !destination.mainThreadId.startsWith("t3:"));
      if ((isLiveRunningHere || demoRunning) && !adhocWhileRunning && steerHere) {
        if (state.attachments.length) {
          showToast("Wait for this turn to finish before sending files");
          return;
        }
        if (!message) return;
        if (typeof window.__fwHandleNlModelRoute === "function") {
          const rActive = window.__fwHandleNlModelRoute(message);
          if (rActive && rActive.matched) {
            if (!rActive.trailingPrompt) {
              draft.value = "";
              inline.value = "";
              updateGoalClarity();
              syncRunningComposerButtons();
              addEntry("system", "Model Router", rActive.target.toastText + ".");
              return;
            }
            message = rActive.trailingPrompt;
          }
        }
        await steerComposerDraft(message);
        return;
      }
      if (!message && (demo || !state.attachments.length)) return;
      if (typeof window.__fwHandleNlModelRoute === "function") {
        const routed = window.__fwHandleNlModelRoute(message);
        if (routed && routed.matched) {
          if (!routed.trailingPrompt) {
            inline.value = "";
            draft.value = "";
            updateGoalClarity();
            addEntry("system", "Model Router", routed.target.toastText + ".");
            return;
          }
          message = routed.trailingPrompt;
        }
      }
      if (demo) {
        if (typeof window.__fwEnsureConversationThread === "function") {
          try {
            if ((await window.__fwEnsureConversationThread(message))?.routedToSideChat) {
              inline.value = draft.value = "";
              updateGoalClarity();
              return;
            }
          } catch (err) {
            window.showToast?.(err.message);
            return;
          }
        }
        addEntry("user", "You", message);
        if (typeof window.__fwRecordLocalThreadMessage === "function" && window.__fwActiveChatThreadId) {
          window.__fwRecordLocalThreadMessage(window.__fwActiveChatThreadId, "user", message);
        }
        inline.value = "";
        draft.value = "";
        updateGoalClarity();
        simulateReply();
      } else if (typeof navigator !== "undefined" && navigator.onLine === false && typeof window.__fwQueueOfflinePrompt === "function") {
        if (state.attachments.length) {
          showToast("Reconnect to send attachments");
          return;
        }
        if (!window.__fwQueueOfflinePrompt(message)) return;
        draft.value = "";
        inline.value = "";
        updateGoalClarity();
        syncRunningComposerButtons();
        setStatus("Pending send · waiting for connection", "warn", "offline", "cached");
      } else {
        dispatchLiveOrchPrompt(message, { skipNlRoute: true, attachments: state.attachments.slice(0, 8) });
      }
    });
    clarify.addEventListener("click", () => { setAskClarify(!getAskClarify(), true); renderOptions(); });
    delegate.addEventListener("click", () => showSheet(sheet.hidden));
    sheetDone.addEventListener("click", () => showSheet(false));
    targetBtn?.addEventListener("click", () => showTargetSheet(targetSheet.hidden));
    targetDone?.addEventListener("click", () => showTargetSheet(false));
    voiceBtn?.addEventListener("click", () => {
      $("composerVoiceBtn")?.click();
      setTimeout(syncOrchTargetFromOverview, 30);
    });
    customizeBtn?.addEventListener("click", () => {
      closePage();
      setTimeout(() => { $("customizeFwBtn")?.click(); }, 40);
    });
    suggestBtn?.addEventListener("click", () => {
      applySuggestPromptsState(!isSuggestPromptsOn());
    });
    starters?.querySelectorAll("[data-orch-starter]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const key = btn.getAttribute("data-orch-starter");
        const ovChip = document.querySelector('[data-goal-starter="' + key + '"]');
        if (ovChip) ovChip.click();
        syncOrchInlineDraft();
        draft.focus();
      });
    });
    [
      [targetEnv, "composerEnv"],
      [targetFamily, "composerFamily"],
      [targetModel, "composerModel"],
      [targetEffortSel, "composerEffort"],
      [targetAccess, "composerAccess"]
    ].forEach(([dst, srcId]) => {
      dst?.addEventListener("change", () => {
        const src = $(srcId);
        if (!src) return;
        src.value = dst.value;
        src.dispatchEvent(new Event("change", { bubbles: true }));
        syncOrchTargetFromOverview();
      });
    });
    dialog.addEventListener("click", (event) => {
      if (!sheet.hidden && !sheet.contains(event.target) && !delegate.contains(event.target)) {
        showSheet(false, false);
      }
      if (targetSheet && !targetSheet.hidden && !targetSheet.contains(event.target) && !targetBtn.contains(event.target)) {
        showTargetSheet(false, false);
      }
    });
    delegateMode.addEventListener("change", () => { setDelegationMode(delegateMode.value, true); renderOptions(); });
    delegateAgents.addEventListener("change", () => { setDelegationAgentCount(delegateAgents.value, true); renderOptions(); });

    if (demo) {
      setStatus("Demo idle", "ok", "Demo model", "42%");
      addEntry("system", "Demo", "Try a goal to see a simulated conversation. Prompts stay in this browser tab.");
    } else if (!document.querySelector("#tab-overview .fw-chats-main")) {
      addEntry("system", "Fleet Watch", "Live Prompter connected over Tailscale. Ask about fleet status, quotas, PRs, or run UI commands.");
    }
    syncRoute();
  }

  function updateGoalClarity() {
    syncOrchInlineDraft?.();
    const ta = $("composerTextarea");
    const box = $("goalClarity");
    const txt = $("goalClarityText");
    if (!ta || !box || !txt) return;
    const res = evaluateGoalClarity(ta.value);
    box.setAttribute("data-clarity", res.state);
    txt.textContent = res.text;
    if (!ta.value.trim()) {
      document.querySelectorAll("[data-goal-starter]").forEach((c) => c.classList.remove("is-selected"));
    }
  }

  function formatAttachSize(bytes) {
    const n = Number(bytes || 0);
    if (!n || n < 0) return "";
    if (n < 1024) return n + " B";
    if (n < 1024 * 1024) return (n / 1024).toFixed(1) + " KB";
    return (n / (1024 * 1024)).toFixed(1) + " MB";
  }

  function isTextLikeFile(file) {
    const mime = String(file.type || "").toLowerCase();
    if (mime.startsWith("text/") || mime.includes("json") || mime.includes("xml") || mime.includes("javascript") || mime.includes("typescript") || mime.includes("yaml")) return true;
    const ext = String(file.name || "").toLowerCase().split(".").pop();
    return ["txt","md","markdown","json","js","ts","tsx","jsx","py","rs","go","java","c","cpp","h","hpp","css","html","xml","yaml","yml","toml","ini","cfg","csv","log","sh","ps1","sql"].includes(ext);
  }

  // Upload workers retain their draft object even while a different composer is visible.
  const attachmentDrafts = new Map();
  let attachmentKey = String(window.__fwActiveChatThreadId || "");
  let attachmentDraft = { attachments: state.attachments, attachmentUploads: state.attachmentUploads };
  for (const field of ["attachments", "attachmentUploads", "attachmentUploadProgress"]) {
    Object.defineProperty(state, field, {
      get: () => attachmentDraft[field],
      set: value => { attachmentDraft[field] = value; }
    });
  }
  window.__fwAttachmentDraft = () => attachmentDraft;
  window.addEventListener("fw:active-thread-changed", () => {
    const key = String(window.__fwActiveChatThreadId || "");
    if (key === attachmentKey) return;
    if (attachmentDraft.attachments.length || attachmentDraft.attachmentUploads) {
      attachmentDrafts.set(attachmentKey, attachmentDraft);
    }
    attachmentKey = key;
    attachmentDraft = attachmentDrafts.get(key) || { attachments: [], attachmentUploads: 0 };
    attachmentDrafts.delete(key);
    renderAttachments();
  });

  window.__fwComposerSnapshot = (followUp = false) => ({
    thread: String(window.__fwActiveChatThreadId || ""),
    route: JSON.stringify([window.__fwMainConsoleRoute?.get?.(), window.__fwMainConsoleRoute?.stayInConsole?.(),
      window.__fwPromptRouting, window.FW_PROJECTS_API?.forThread?.(window.__fwActiveChatThreadId)?.id,
      composerIntent(), $("composerEnv")?.value, $("orchDecision")?.value, state.delegation,
      typeof getAskClarify === "function" && getAskClarify(),
      ...(followUp ? [state.mode] : []), !!window.__fwSaveBacklogOn,
      ...(followUp ? [window.FW_PROJECTS_API?.forThread?.(window.__fwActiveChatThreadId)?.target] : [])]),
    uploads: state.attachmentUploads,
    attachments: state.attachments.slice()
  });
  window.__fwHasComposerAttachments = () => Boolean(state.attachmentUploads || state.attachments.length);

  async function sendT3Draft(chat, message, attachments, inputs = [], requestedMode, orbitInput) {
    const owner = window.__fwAttachmentDraft?.() || state;
    const sent = (attachments ?? owner.attachments).slice();
    const pref = requestedMode || window.__fwSteerQueuePref?.();
    const mode = pref === "queue" || pref === "steer" ? pref : "auto";
    const controls = window.__fwSteerQueue;
    if (!message.trim() && !sent.length) return false;
    const submitted = inputs.map(input => input.value);
    const input = orbitInput || inputs[0];
    const origin = orbitInput ? "orbit" : "chats";
    if (mode === "steer" && controls?.isFullAccessT3?.(chat)) {
      const empty = () => !input?.value.trim() && (!!orbitInput || !state.attachments.length);
      controls.showT3QueueFallback(chat, () => {
        if (!orbitInput && state.attachmentUploads) {
          showToast("Wait for the attachments to finish uploading");
          return false;
        }
        const files = orbitInput ? [] : state.attachments.slice(0, 8);
        const current = window.__fwCurrentT3?.();
        if (current?.id !== chat.id) return false;
        return sendT3Draft(current, input.value.trim(), files, inputs, "queue", orbitInput);
      }, empty, input, orbitInput ? $("orbitPrompterBar") : undefined);
      return false;
    }
    return deliver(mode);

    async function deliver(deliveryMode) {
      const pending = controls?.fallbackToken?.();
      const token = pending && pending.id === chat.id && pending.origin === origin ? pending : null;
      const revision = orbitInput?.fwRevision;
      const orbitValue = orbitInput?.value;
      // A user can retype the same text before the receipt arrives.
      let edited = false;
      const markEdited = () => { edited = true; };
      for (const input of inputs) input.addEventListener?.("input", markEdited);
      try {
        if (await window.__fwReplyT3(chat, message, sent, deliveryMode) !== true) return false;
      } catch (_) { return false; }
      finally {
        for (const input of inputs) input.removeEventListener?.("input", markEdited);
      }
      const activeToken = controls?.fallbackToken?.();
      const resubmitted = activeToken && activeToken !== token && activeToken.input === input
        && activeToken.origin === origin && activeToken.id === chat.id;
      controls?.clearT3QueueFallback?.(chat, token);
      if (sent.length) removeAttachments(sent, owner);
      if (resubmitted) return true;
      if (orbitInput) {
        if (window.__fwCurrentT3()?.id === chat.id && orbitInput === $("orbitPromptInput")
            && revision === orbitInput.fwRevision && orbitInput.value === orbitValue
            && orbitValue.trim() === message) orbitInput.value = "";
      } else if (!edited && submitted[0]?.trim() === message && window.__fwCurrentT3()?.id === chat.id
          && inputs.every((input, i) => input.value === submitted[i])) {
        for (const input of inputs) input.value = "";
        updateGoalClarity();
      }
      return true;
    }
  }

  window.__fwAttachmentsUploading = () => Boolean(state.attachmentUploads);
  function releaseAttachments(items) {
    if (!Array.isArray(items)) return;
    items.forEach((item) => {
      item?.cancelUpload?.();
      if (item?.previewUrl) {
        URL.revokeObjectURL(item.previewUrl);
        delete item.previewUrl;
      }
    });
  }
  function takeComposerAttachments() {
    if (!state.attachments.length) return [];
    const taken = state.attachments.slice();
    state.attachments = [];
    renderAttachments();
    return taken;
  }
  window.__fwTakeComposerAttachments = takeComposerAttachments;
  window.__fwReleaseAttachments = releaseAttachments;

  function removeAttachments(items, owner = state) {
    const removed = owner.attachments.filter(item => items.includes(item));
    owner.attachments = owner.attachments.filter(item => !items.includes(item));
    window.__fwReleaseAttachments?.(removed);
    if (owner === state || owner === window.__fwAttachmentDraft?.()) renderAttachments();
  }

  function renderAttachments() {
    window.__fwSyncComposerButtons?.();
    window.__fwSteerQueue?.render?.();
    [$("composerChips"), $("orchAttachChips")].forEach((host) => {
      if (!host) return;
      host.innerHTML = "";
      state.attachments.forEach((item) => {
        if (!item) return;
        const name = typeof item === "string" ? item : String(item?.name || "file");
        const sizeLabel = typeof item === "object" && item?.size ? (" (" + formatAttachSize(item.size) + ")") : "";
        const chip = document.createElement("span");
        chip.title = name + sizeLabel;
        const label = document.createElement("span");
        label.textContent = chip.title;
        const preview = item.previewUrl || (/^data:image\//i.test(item.data_url) && item.data_url);
        if (preview) {
          chip.className = "attach-thumb";
          const img = document.createElement("img");
          img.alt = name;
          img.addEventListener("error", () => {
            chip.className = "attach-chip";
            img.replaceWith(label);
          }, { once: true });
          img.src = preview;
          chip.appendChild(img);
        } else {
          chip.className = "attach-chip";
          chip.appendChild(label);
        }
        const btn = document.createElement("button");
        btn.type = "button";
        btn.setAttribute("aria-label", "Remove " + name);
        btn.textContent = "×";
        btn.addEventListener("click", () => removeAttachments([item]));
        chip.appendChild(btn);
        host.appendChild(chip);
      });
    });
  }

