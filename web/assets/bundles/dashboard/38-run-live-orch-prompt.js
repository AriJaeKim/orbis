    async function runLiveOrchPrompt(message, opts) {
      const attachments = opts?.sideChat ? [] : (opts?.attachments ?? []);
      let promptText = String(message || "").trim() || (attachments.length ? "Review the attached files." : "");
      if (!(opts && opts.skipNlRoute) && typeof window.__fwHandleNlModelRoute === "function") {
        const routed = window.__fwHandleNlModelRoute(promptText);
        if (routed && routed.matched) {
          if (!routed.trailingPrompt) {
            inline.value = "";
            draft.value = "";
            updateGoalClarity();
            addEntry("system", "Model Router", routed.target.toastText + ".");
            return { ok: true, handled: true, routedModel: routed.target.model, provider: routed.target.apiProvider };
          }
          promptText = routed.trailingPrompt;
        }
      }
      const initialThread = String(window.__fwActiveChatThreadId || "");
      const initialDraft = window.__fwAttachmentDraft?.();
      let createdProject = opts?.project;
      const destination = !opts?.targetThreadId && !opts?.sideChat && !createdProject
        ? window.__fwSelectedDestination?.() : undefined;
      if (destination) {
        const finishChoice = window.FW_PROJECT_CREATE?.pendingChoice?.();
        const submittedDraft = inline.value;
        if (typeof getAskClarify === "function" && getAskClarify()) {
          await window.__fwLoadChatThread?.(destination.mainThreadId);
          if (window.__fwActiveChatThreadId !== destination.mainThreadId) {
            return { ok: false, error: "Project thread unavailable" };
          }
        }
        if (destination.mainThreadId.startsWith("t3:")) {
          // A bridge thread cannot be submitted to the native prompt endpoint.
          let result;
          try {
            result = await window.fwSubmitProjectPrompt(destination, promptText, attachments);
          } catch (err) {
            window.showToast?.(err.message);
            return { ok: false, error: err.message };
          }
          if (!result?.accepted) return { ok: false, error: "T3 did not confirm delivery." };
          const sameChoice = finishChoice === window.FW_PROJECT_CREATE?.pendingChoice?.();
          finishChoice?.();
          if (!opts?.queued && attachments.length) removeAttachments(attachments, initialDraft || state);
          if (String(window.__fwActiveChatThreadId || "") === initialThread) {
            if (!opts?.queued && !opts?.fromOrbit && sameChoice && submittedDraft?.trim() === String(message).trim()
                && inline.value === submittedDraft && draft.value === submittedDraft) {
              inline.value = draft.value = "";
              updateGoalClarity();
            }
            window.__fwShowDestination?.(destination.mainThreadId, "Project orchestrator \u00b7 " + destination.name);
          }
          return result;
        }
        createdProject = destination;
        finishChoice?.();
      }
      if (!opts?.targetThreadId && !opts?.sideChat && !createdProject && window.__fwPromptRouting?.projectMode === "create") {
        try { createdProject = await window.FW_PROJECT_CREATE?.preparePrompt?.(promptText); }
        catch (err) { return { ok: false, error: err.message }; }
      }
      const adhocSend = !opts?.targetThreadId && !opts?.sideChat && !createdProject &&
        (destination === null || (!window.FW_PROJECTS_API?.forThread?.(window.__fwActiveChatThreadId) && isAdhocRoutingActive()));
      const promptId = opts?.promptId || ("p_" + Date.now() + "_" + Math.random().toString(36).slice(2, 8));
      let detachedAttachments = [];
      const sendThreadKey = String(createdProject?.mainThreadId || initialThread);
      const isSameComposerThread = () => String(window.__fwActiveChatThreadId || "") === sendThreadKey;
      const MAX_COMPOSER_ATTACHMENTS = 8;
      const MAX_FAILED_ATTACHMENT_RECOVERIES = 8;
      const failedRecoveries = window.__fwFailedAttachmentRecoveries
        || (window.__fwFailedAttachmentRecoveries = new Map());
      if (!window.__fwFailedAttachmentRecoveryBound && typeof document !== "undefined" && typeof document.addEventListener === "function") {
        window.__fwFailedAttachmentRecoveryBound = true;
        document.addEventListener("click", (ev) => {
          const btn = ev?.target?.closest?.("[data-fw-failed-attach-action]");
          if (!btn) return;
          const id = btn.getAttribute("data-fw-failed-attach-id") || "";
          const action = btn.getAttribute("data-fw-failed-attach-action") || "";
          const rec = failedRecoveries.get(id);
          const row = btn.closest?.(".orch-entry") || btn.parentElement;
          const pair = row?.querySelectorAll?.(`[data-fw-failed-attach-id="${id}"]`) || [btn];
          if (!rec) {
            pair.forEach((el) => { el.disabled = true; });
            if (action === "restore") btn.textContent = "Expired";
            return;
          }
          if (action === "restore") {
            if (!rec.items.length && (draft.value || inline.value || state.attachments.length)) {
              window.showToast?.("Clear the composer before restoring the prompt");
              return;
            }
            if (Number(state.attachmentUploads) > 0) {
              window.showToast?.("Wait for current uploads to finish before restoring");
              return;
            }
            if (state.attachments.length + rec.items.length > MAX_COMPOSER_ATTACHMENTS) {
              window.showToast?.("Remove some attachments first (max " + MAX_COMPOSER_ATTACHMENTS + " files)");
              return;
            }
            failedRecoveries.delete(id);
            state.attachments = state.attachments.concat(rec.items);
            if (!String(draft.value || "").trim() && !String(inline.value || "").trim() && rec.promptText) {
              inline.value = rec.promptText;
              draft.value = rec.promptText;
            }
            renderAttachments();
            updateGoalClarity();
            pair.forEach((el) => { el.disabled = true; });
            btn.textContent = "Restored";
          } else if (action === "discard") {
            failedRecoveries.delete(id);
            window.__fwReleaseAttachments?.(rec.items);
            pair.forEach((el) => { el.disabled = true; });
            btn.textContent = "Discarded";
          }
        });
      }
      const restoreOrStashDetachedAttachments = (items, failedPromptText, reason) => {
        if (!items.length && !failedPromptText) return false;
        const composerIdle = isSameComposerThread()
          && !String(draft.value || "").trim() && !String(inline.value || "").trim()
          && !state.attachments.length && !(Number(state.attachmentUploads) > 0);
        if (composerIdle) {
          state.attachments = items.slice();
          renderAttachments();
          return true;
        }
        const saved = items.slice();
        const recoveryId = "fa_" + Date.now() + "_" + Math.random().toString(36).slice(2, 8);
        const markRecoveryControlsExpired = (key, record) => {
          const seenEls = new Set();
          const expireEl = (el) => {
            if (!el || seenEls.has(el)) return;
            seenEls.add(el);
            el.disabled = true;
            if (el === record?.restoreBtn || el.getAttribute?.("data-fw-failed-attach-action") === "restore") {
              el.textContent = "Expired";
            }
          };
          if (Array.isArray(record?.controls)) record.controls.forEach(expireEl);
          if (typeof document !== "undefined" && typeof document.querySelectorAll === "function") {
            document.querySelectorAll(`[data-fw-failed-attach-id="${key}"]`).forEach(expireEl);
          }
        };
        while (failedRecoveries.size >= MAX_FAILED_ATTACHMENT_RECOVERIES) {
          const oldestKey = failedRecoveries.keys().next().value;
          const oldest = failedRecoveries.get(oldestKey);
          failedRecoveries.delete(oldestKey);
          if (oldest?.items?.length) window.__fwReleaseAttachments?.(oldest.items);
          markRecoveryControlsExpired(oldestKey, oldest);
        }
        const rec = { items: saved, promptText: failedPromptText || "", controls: [], restoreBtn: null };
        failedRecoveries.set(recoveryId, rec);
        const names = saved.map((a) => String(a?.name || "file")).join(", ");
        const cleanReason = String(reason || "").trim();
        const attachMsg = cleanReason
          ? ("Send failed (" + cleanReason + "); kept separate from your current draft: " + names + " ")
          : ("Send failed; kept separate from your current draft: " + names + " ");
        const promptMsg = cleanReason
          ? ("Prompt was not sent (" + cleanReason + "). ")
          : "Prompt was not sent. ";
        if (!isSameComposerThread() && typeof sendThreadKey !== "undefined" && window.__fwAttachmentDraft) {
          rec.threadKey = sendThreadKey;
          rec.message = saved.length ? attachMsg : promptMsg;
        }
        const entry = !rec.message && typeof addEntry === "function"
          ? addEntry("system", saved.length ? "Attachments" : "Prompt",
              saved.length ? attachMsg : promptMsg)
          : null;
        if ((rec.message || entry?.row) && typeof document !== "undefined") {
          const restoreBtn = document.createElement("button");
          restoreBtn.type = "button";
          restoreBtn.className = "mini-btn";
          restoreBtn.textContent = "Restore to composer";
          restoreBtn.setAttribute("data-fw-failed-attach-id", recoveryId);
          restoreBtn.setAttribute("data-fw-failed-attach-action", "restore");
          const dismissBtn = document.createElement("button");
          dismissBtn.type = "button";
          dismissBtn.className = "mini-btn";
          dismissBtn.textContent = "Discard";
          dismissBtn.setAttribute("data-fw-failed-attach-id", recoveryId);
          dismissBtn.setAttribute("data-fw-failed-attach-action", "discard");
          rec.controls = [restoreBtn, dismissBtn];
          rec.restoreBtn = restoreBtn;
          entry?.row.append(restoreBtn, " ", dismissBtn);
        }
        if (saved.length) window.showToast?.("Previous send failed; its attachments were kept separate from your current draft");
        return false;
      };
      if (adhocSend) {
        const finishChoice = window.FW_PROJECT_CREATE?.pendingChoice?.();
        if (!opts?.queued) {
          inline.value = "";
          draft.value = "";
          if (attachments.length) {
            detachedAttachments = attachments.filter((item) => state.attachments.includes(item));
            if (detachedAttachments.length) {
              state.attachments = state.attachments.filter((item) => !detachedAttachments.includes(item));
              renderAttachments();
            }
          }
          updateGoalClarity();
        }
        return Promise.resolve(submitComposer(undefined, {
          promptId, skipNlRoute: true, skipEnsureThread: true, adhoc: true, attachments,
          livePrompt: promptText, queuedPrompt: opts?.queued ? promptText : undefined
        }))
          .catch((err) => ({ ok: false, error: err?.message || "request failed" }))
          .then((result) => {
            const composerIdle = isSameComposerThread()
              && !String(draft.value || "").trim() && !String(inline.value || "").trim()
              && !state.attachments.length && !(Number(state.attachmentUploads) > 0);
            let restored = false;
            if (attachments.length) {
              if (result?.ok) {
                if (!opts?.queued) window.__fwReleaseAttachments?.(attachments);
              } else if (!opts?.queued && detachedAttachments.length) {
                restored = restoreOrStashDetachedAttachments(detachedAttachments, promptText, result?.error);
                detachedAttachments = [];
              } else if (!opts?.queued) {
                window.__fwReleaseAttachments?.(attachments);
              }
            }
            if (result?.ok && finishChoice) finishChoice();
            return finishAdhocDispatch(result, promptText, restored || composerIdle);
          });
      }
      const backgroundProject = createdProject?.mainThreadId && createdProject.mainThreadId !== window.__fwActiveChatThreadId
        && initialThread !== String(window.__fwActiveChatThreadId || "");
      if (opts?.overview && !backgroundProject) openPage(true);
      if (!opts?.queued && !opts?.sideChat && !opts?.existingEntry) {
        if (!backgroundProject) inline.value = draft.value = "";
        if (attachments.length) {
          const owner = initialDraft || state;
          detachedAttachments = attachments.filter((item) => owner.attachments.includes(item));
          if (detachedAttachments.length) {
            owner.attachments = owner.attachments.filter((item) => !detachedAttachments.includes(item));
            if (owner === (window.__fwAttachmentDraft?.() || state)) renderAttachments();
          }
        }
        afterSendPaint(() => {
          if (!inline.value && !draft.value) updateGoalClarity();
        });
      }
      const displayText = window.fwThreadMedia?.withUploads(promptText, attachments) ?? promptText;
      const userEntry = opts?.existingEntry || (backgroundProject
        ? { row: document.createElement("article") }
        : addEntry("user", "You", displayText, { sending: true }));
      if (!opts?.existingEntry && attachments.length) {
        window.fwThreadMedia?.appendInlineUploads(userEntry.row.querySelector(".fw-md"), attachments);
      }
      const receipt = userEntry.row.querySelector(".orch-send-state") || document.createElement("div");
      receipt.className = "orch-send-state";
      receipt.setAttribute("role", "status");
      receipt.textContent = "Working…";
      userEntry.row.append(receipt);
      if (!backgroundProject) jumpToLatest();
      const fail = (reason, targetThreadId) => {
        receipt.textContent = "Send failed: " + reason + " ";
        if (opts?.sideChat || opts?.queued) return { ok: false, error: reason };
        const retry = document.createElement("button");
        retry.type = "button";
        retry.className = "mini-btn";
        retry.textContent = "Retry";
        retry.addEventListener("click", () => {
          if (liveDispatchKeys.has(_fwViewedTurnKey()) || !stream.contains(userEntry.row)) return;
          if (retry.disabled) return;
          retry.disabled = true;
          dispatchLiveOrchPrompt(promptText, {
            existingEntry: userEntry, skipNlRoute: true, promptId, project: createdProject,
            skipEnsureThread: !!targetThreadId, targetThreadId, attachments
          });
        });
        receipt.append(retry);
        return { ok: false, error: reason };
      };
      let stayTargetId = opts?.targetThreadId || createdProject?.mainThreadId || "";
      let stayInConsole = false;
      if (destination) {
        window.__fwShowDestination?.(stayTargetId, "Project orchestrator \u00b7 " + destination.name);
      }
      if (!createdProject && !opts?.skipEnsureThread) {
        try {
          const target = await window.__fwEnsureConversationThread?.(promptText, userEntry.row, afterSendPaint, attachments.length > 0, displayText, true);
          if (target?.routedToSideChat) {
            if (detachedAttachments.length) {
              restoreOrStashDetachedAttachments(detachedAttachments, "");
              detachedAttachments = [];
            }
            return { ok: true, handled: true, ...target };
          }
          stayTargetId = String(target?.threadId || sendThreadKey);
          stayInConsole = Boolean(target?.stayedInConsole);
          if (opts?.queued && stayTargetId) opts.onTarget?.(stayTargetId);
        } catch (err) {
          if (!opts?.queued && !userEntry.row.isConnected) {
            const composerIdle = restoreOrStashDetachedAttachments(detachedAttachments, promptText, err?.message);
            detachedAttachments = [];
            if (composerIdle) {
              inline.value = promptText;
              draft.value = promptText;
            }
            updateGoalClarity();
            window.showToast?.(err.message);
          }
          return fail(err.message || "Could not create thread");
        }
      }
      if (opts?.followUp && (stayTargetId !== window.__fwActiveChatThreadId || window.__fwCurrentT3?.())) {
        return fail("Thread changed. Review the queued prompt.");
      }
      if (opts?.route && opts.route !== window.__fwComposerSnapshot(opts.followUp).route && !createdProject) {
        return fail("Destination changed. Review the queued prompt.");
      }
      const originThreadId = String(stayTargetId || window.__fwActiveChatThreadId || "");
      const startClearMarker = String(window.__fwThreadClearEpoch?.get(originThreadId) || "");
      if (originThreadId && !userEntry.recorded) {
        const uploadIds = attachments.map((item) => item?.upload_id).filter((id) => typeof id === "string" && id);
        window.__fwRecordLocalThreadMessage?.(
          originThreadId, "user", displayText, undefined, undefined,
          uploadIds.length ? { upload_ids: uploadIds } : undefined
        );
        userEntry.recorded = true;
      }
      window.__fwActivePromptId = promptId;
      window.__fwOrchRunningThreadId = originThreadId;
      let turnOutcome = null;
      setOrchSendRunning(true, promptId, originThreadId);
      const liveTurn = window.__fwWorkingTurns?.get(_fwTurnKey(originThreadId)) || null;
      if (liveTurn?.promptId === promptId) liveTurn.promptText = promptText;
      // Turn is now tracked in __fwWorkingTurns under originThreadId; release the pre-turn
      // dispatch lock so Main Console (e.g. Stay in Console) is never blocked for the full turn.
      opts?.onDispatched?.();
      const onOrigin = () => {
        const v = String(window.__fwActiveChatThreadId || "");
        return v === originThreadId || (stayInConsole && v === "main-console");
      };
      if (onOrigin()) setStatus("Running", "running", $("composerFamily")?.value || "Auto", "live");
      if (attachments.length && state.attachments.some((item) => attachments.includes(item))) {
        state.attachments = state.attachments.filter((item) => !attachments.includes(item));
        renderAttachments();
      }
      return Promise.resolve(submitComposer(undefined, {
        promptId, skipNlRoute: true, skipEnsureThread: true, livePrompt: promptText, displayText: userEntry.row.dataset?.rawMessage, receipt,
        sideChat: opts?.sideChat, afterSendPaint, project: createdProject,
        targetThreadId: stayTargetId || undefined, attachments, followUp: opts?.followUp,
      })).then((result) => {
        if (result?.ok || result?.aborted) {
          receipt.textContent = result.aborted ? "Stopped" : "Sent";
          if (!opts?.queued && attachments.length) {
            window.__fwReleaseAttachments?.(attachments);
            detachedAttachments = [];
          }
        }
        if (result && result.aborted) {
          if (onOrigin()) {
            addEntry("system", "Fleet Watch", "Prompt stopped.");
            setStatus("Stopped", "", "local", "live");
          }
          return result;
        } else if (result && result.ok && result.reply) {
          if (onOrigin()) chatPromptId = result.id || promptId || "";
          const provName = result.provider || result.routed_provider || liveTurn?.route?.provider || "";
          const modName = result.executed_model || result.model || liveTurn?.route?.model || "";
          const execution = { provider: provName, model: modName, effort: result.effort, usage: result.usage };
          const label = [provName, modName].filter(Boolean).join(" · ") || "Fleet Watch";
          const turnRagTrace = result.rag_trace || result.rag || null;
          if (onOrigin()) {
            const auto = result.routedFromAuto ?? !!result.auto_classification;
            const route = fwResolvedRouteLabel(provName, modName, auto, execution.effort);
            const policy = result.auto_classification;
            const explanation = [route || "Route unknown", auto ? policy?.category || "Automatic selection" : "Direct provider",
              policy?.routed_tier, ...(Array.isArray(policy?.matched_rules) ? policy.matched_rules : []),
              result.attempts?.length > 1 ? result.attempts.length + " attempts" : ""].filter(Boolean).join(" · ");
            if (typeof showRouteDecision === "function") showRouteDecision(explanation);
            fwResolvedRoute = { provider: provName, model: modName, effort: execution.effort };
            addEntry("assistant", label, result.reply, {
              ...execution,
              snapshot: { ...liveTurn?.snapshot, routedFromAuto: auto,
                thinkingLines: [...(liveTurn?.snapshot?.thinkingLines || []), explanation] },
              message_id: result.message_id,
              latency_ms: result.latency_ms,
              thinking: result.thinking || result.reasoning || "",
              rag_trace: turnRagTrace,
              rag_context_preview: result.rag_context_preview || ""
            });
          }
          const currentClearMarker = String(window.__fwThreadClearEpoch?.get(originThreadId) || "");
          if (typeof window.__fwRecordLocalThreadMessage === "function" && originThreadId && currentClearMarker === startClearMarker) {
            window.__fwRecordLocalThreadMessage(originThreadId, "assistant", result.reply, label, turnRagTrace, execution);
          }
          const sec = result.latency_ms ? (result.latency_ms / 1000).toFixed(1) + "s" : "ok";
          if (onOrigin()) setStatus("Ready (" + sec + ")", "ok", modName || "bonsai", "live");
          try {
            window.dispatchEvent(new CustomEvent("fw:orch-prompt-finished", {
              detail: { promptId, ok: true, provider: provName, model: modName, reply: result.reply, latency_ms: result.latency_ms,
                threadId: originThreadId || result.thread_id, projectId: result.replyProjectId,
                messageId: result.message_id || result.id || promptId,
                handled: result.handled, partial: result.partial || result.streaming }
            }));
          } catch (_) {}
          return result;
        } else {
          // A lost response can follow a successful submission. Only the user may retry it.
          if (!result?.ok) {
            const reason = result?.networkError ? "Delivery unknown. Check the thread before retrying." : (result?.error || "Request failed");
            fail(reason, originThreadId);
            if (!opts?.queued && !userEntry.row.isConnected && attachments.length) {
              restoreOrStashDetachedAttachments(attachments, promptText);
              detachedAttachments = [];
            }
          }
          if (onOrigin()) setStatus("Ready", "ok", "local", "live");
          try {
            window.dispatchEvent(new CustomEvent("fw:orch-prompt-finished", {
              detail: { promptId, ok: false, error: (result && result.error) || "request failed" }
            }));
          } catch (_) {}
          return result;
        }
      }).catch((err) => {
        const errMsg = err?.message || "request failed";
        fail(errMsg, originThreadId);
        if (!opts?.queued && !userEntry.row.isConnected && attachments.length) {
          restoreOrStashDetachedAttachments(attachments, promptText);
          detachedAttachments = [];
        }
        if (onOrigin()) setStatus("Error", "blocked", "local", "n/a");
        return { ok: false, error: errMsg };
      }).then((outcome) => {
        turnOutcome = outcome;
        return outcome;
      }).finally(() => {
        if (window.__fwActivePromptId === promptId) window.__fwActivePromptId = "";
        if (window.__fwOrchRunningThreadId === originThreadId) window.__fwOrchRunningThreadId = "";
        setOrchSendRunning(false, promptId, originThreadId);
        // Lets the follow-up queue recover unread steers and drain the next queued message.
        try {
          window.dispatchEvent(new CustomEvent("fw:orch-turn-ended", {
            detail: {
              promptId,
              threadKey: originThreadId,
              stopped: Boolean(turnOutcome && turnOutcome.aborted),
              offline: Boolean(turnOutcome && turnOutcome.networkError),
              ackRequired: turnOutcome?.ack_required === true,
              drainedSteers: (turnOutcome && Array.isArray(turnOutcome.drained_steers)) ? turnOutcome.drained_steers : []
            }
          }));
        } catch (_) {}
      });
    }
    window.__fwOrchAddEntry = addEntry;
    window.__fwOrchDispatchPrompt = dispatchLiveOrchPrompt;
    // Any thread busy (background pollers back off) vs. the thread on screen (composer, follow-up queue).
    window.__fwOrchIsRunning = () => Boolean(window.__fwWorkingTurns?.size || demoRunning || liveDispatchKeys.size);
    window.__fwOrchIsPreparingHere = () => liveDispatchKeys.has(_fwViewedTurnKey()) && !window.__fwWorkingTurn;
    window.__fwOrchIsRunningHere = () => Boolean((typeof liveRunning === "function" ? liveRunning() : liveRunning) || demoRunning || liveDispatchKeys.has(_fwViewedTurnKey()));

    const STEER_STATE_WAITING = "waiting to be read";
    const STEER_STATE_FOLLOW_UP = "turn ended · queued";
    const STEER_STATE_UNSENT = "not delivered · kept in queue";
