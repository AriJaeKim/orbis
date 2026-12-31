  function collect(state, steers, requiresAck) {
    for (const steer of steers) {
      if (!steer?.id || !steer.message) continue;
      const requestId = steer.requestId || steer.request_id || state.found.get(steer.id)?.requestId;
      const original = steerIntents.get(requestId);
      const intent = state.found.get(steer.id)?.intent ??
        (original?.promptId === state.promptId ? original.intent : undefined);
      state.found.set(steer.id, { message: steer.message, requestId, intent });
      if (requiresAck) state.ackIds.add(steer.id);
    }
  }
  async function sweep(promptId, threadKey, drained, ackRequired = false) {
    if (!promptId) return;
    let state = pendingSweeps.get(promptId);
    if (!state) {
      state = { promptId, threadKey: threadKeyOf(threadKey), found: new Map(), ackIds: new Set(), delay: SWEEP_RETRY_MS };
      pendingSweeps.set(promptId, state);
    }
    if (Array.isArray(drained)) collect(state, drained, ackRequired);
    if (state.running) {
      // A late steer may have missed the in-flight GET.
      state.again = true;
      return;
    }
    window.clearTimeout(state.timer);
    state.running = true;
    let complete = false;
    try {
      complete = await recoverSteers(promptId, state);
    } catch (_) {
      // A lost acknowledgement can safely replay the same IDs.
    }
    state.running = false;
    const retry = () => sweep(promptId, state.threadKey);
    if (state.again) {
      state.again = false;
      return retry();
    }
    if (complete) pendingSweeps.delete(promptId);
    else {
      state.timer = window.setTimeout(retry, state.delay);
      state.delay = Math.min(MAX_SWEEP_RETRY_MS, state.delay * 2);
    }
  }
  if (typeof fwOnReconnect === "function") fwOnReconnect(() => {
    for (const [id, state] of pendingSweeps) {
      if (!state.running) sweep(id, state.threadKey);
    }
  });

  async function recoverSteers(promptId, state) {
    const steerQuery = "/v1/prompt/steer?id=";
    const steerPath = steerQuery.split("?")[0];
    const { threadKey, found, ackIds } = state;
    let drained = false;
    try {
      const data = await fwTimedRequest(SWEEP_REQUEST_MS, async signal => {
        const resp = await fetch(steerQuery + encodeURIComponent(promptId) + "&drain=1", {
          credentials: "same-origin", cache: "no-store", signal
        });
        return resp.ok ? resp.json() : null;
      });
      if (Array.isArray(data?.steers)) {
        collect(state, data.steers, data.ack_required === true);
        drained = true;
      }
    } catch (_) {}
    if (!found.size && !ackIds.size) return drained;
    const t = bucket(threadKey);
    const entries = [];
    const original = t.items.slice();
    for (const [id, { message, requestId, intent }] of found) {
      if (seenSteerIds.has(id)) continue;
      const sideId = window.__fwSideChat?.recover(threadKey, id, requestId, promptId);
      const item = newItem(String(message), id);
      item.intent = intent;
      if (sideId) item.sideId = sideId;
      placeFollowUp(t, item, promptId, requestId);
      entries.push(item);
    }
    if (!persist()) {
      t.items = original;
      for (const item of entries) seenSteerIds.delete(item.steerId);
      if (state.delay === SWEEP_RETRY_MS) toast("Could not save queued steers. Retrying.");
      return false;
    }
    found.clear();
    if (entries.length) {
      refresh();
      toast("Steer arrived after the turn ended · queued");
      scheduleDrain();
    }
    // Only acknowledge the snapshot persisted above. New arrivals wait for the next sweep.
    const ids = [...ackIds];
    for (let i = 0; i < ids.length; i += MAX_STEER_ACK_IDS) {
      const batch = ids.slice(i, i + MAX_STEER_ACK_IDS);
      const resp = await fwTimedRequest(SWEEP_REQUEST_MS, signal => fetch(steerPath, {
        method: "POST", credentials: "same-origin", signal,
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ id: promptId, ack_ids: batch })
      }));
      if (!resp.ok) return false;
      for (const id of batch) ackIds.delete(id);
    }
    return drained;
  }

  async function runFollowUp(key, item) {
    if (delivering.has(item.id) || key !== currentKey() || bucket(key).items[0] !== item) return;
    if (typeof matchesIntent === "function" && !matchesIntent(key, item)) return;
    const attachments = typeof queuedAttachments !== "undefined" ? (queuedAttachments.get(item.id) || []) : [];
    if (item.attachmentMeta?.length && !attachments.length) {
      const t = bucket(key);
      t.paused = true;
      t.pauseReason = "reattach";
      persist();
      toast("Re-attach file before resuming");
      refresh();
      return;
    }
    delivering.add(item.id);
    refresh();
    const side = item.sideId && window.__fwSideChat;
    if (side) side.update(key, item.sideId, "Running");
    let result;
    try {
      result = await window.__fwOrchDispatchPrompt?.(item.text, {
        sideChat: !!side, queued: true, skipEnsureThread: true, skipNlRoute: true,
        targetThreadId: key, followUp: true, route: item.intent?.route, attachments, promptId: item.id
      });
    } catch { result = null; }
    delivering.delete(item.id);
    if (result?.ok === true && !result.aborted && !result.networkError && !result.detached && !result.ad_hoc
        && (!result.thread_id || result.thread_id === key) && (!result.prompt_id || result.prompt_id === item.id)) {
      takeItem(key, item.id);
      if (typeof queuedAttachments !== "undefined") {
        const released = queuedAttachments.get(item.id);
        queuedAttachments.delete(item.id);
        if (released?.length) window.__fwReleaseAttachments?.(released);
      }
      if (side) side.update(key, item.sideId, "Sent");
    } else {
      item.failed = true;
      bucket(key).paused = true;
      persist();
      if (side) side.update(key, item.sideId, "Failed");
      toast("Delivery unconfirmed. Check the thread before resuming.");
    }
    refresh();
  }

  // Detached turns run outside the foreground composer. Only drain after the
  // daemon confirms the selected Ad-Hoc turn has finished.
  async function tryDrain() {
    const key = currentKey();
    const t = store.threads[key];
    if (!t || !t.items.length || t.paused || drainingThreads.has(key) || isRunActive() || window.__fwHasComposerAttachments?.()) return;
    if (typeof navigator !== "undefined" && navigator.onLine === false) return;
    drainingThreads.add(key);
    let delay = DRAIN_SETTLE_MS;
    const head = t.items[0];
    try {
      if (delivering.has(head.id)) return;
      if (hasMissingAttachments(head)) {
        t.paused = true;
        t.pauseReason = "reattach";
        persist();
        toast("Re-attach file before resuming");
        refresh();
        return;
      }
      if (head.sideId && key.startsWith("adhoc_")) {
        const response = await fetch("/v1/adhoc/" + encodeURIComponent(key), {
          credentials: "same-origin", cache: "no-store"
        });
        const data = response.ok && await response.json();
        if (currentKey() !== key || t.items[0] !== head || t.paused || isRunActive()) return;
        if (data?.ok !== true || data.thread?.id !== key) throw Error();
        if (data.thread.status === "running") {
          delay = 1800;
          return;
        }
        if (!["completed", "failed"].includes(data.thread.status)) throw Error();
      }
      await runFollowUp(key, head);
    } catch {
      if (head.sideId && t.items[0] === head) {
        t.paused = true;
        persist();
        window.__fwSideChat?.update(key, head.sideId, "Failed");
        refresh();
      }
    } finally {
      window.setTimeout(() => drainingThreads.delete(key), delay);
    }
  }
  function scheduleDrain() {
    window.setTimeout(tryDrain, DRAIN_SETTLE_MS);
  }

  function setMode(next) {
    sendMode = SEND_MODES.includes(next) ? next : "auto";
    try { localStorage.setItem(MODE_KEY, sendMode); } catch (_) {}
    refresh();
  }
  qResume.addEventListener("click", () => {
    const t = bucket(currentKey());
    const missingItem = t.items.find(hasMissingAttachments);
    if (missingItem && attachmentsUploadingNow()) {
      t.paused = true;
      t.pauseReason = "reattach";
      persist();
      toast("Wait for the replacement attachments to finish uploading");
      refresh();
      return;
    }
    if (missingItem && hasAttachmentsNow() && typeof window.__fwTakeComposerAttachments === "function") {
      const replacement = window.__fwTakeComposerAttachments();
      if (replacement.length) {
        queuedAttachments.set(missingItem.id, replacement);
        missingItem.attachmentMeta = replacement.map((a) => ({ name: String(a?.name || "file"), size: Number(a?.size || 0) }));
      }
    }
    if (t.items.length && hasMissingAttachments(t.items[0])) {
      t.paused = true;
      t.pauseReason = "reattach";
      persist();
      toast("Attach replacement file(s) in the composer or remove the item to resume");
      refresh();
      return;
    }
    // A restored legacy item or an unattributed daemon recovery needs explicit consent.
    for (const item of t.items) item.intent ??= captureIntent();
    if (t.items.length && !matchesIntent(currentKey(), t.items[0])) return;
    t.paused = false;
    t.pauseReason = t.items.some(hasMissingAttachments) ? "reattach" : "";
    persist();
    refresh();
    scheduleDrain();
  });
  function takeDraft() {
    const text = (draft.value || "").trim();
    if (!text) return "";
    draft.value = "";
    draft.dispatchEvent(new Event("input", { bubbles: true }));
    return text;
  }
  function queueDraft(intent, text, attachments) {
    const key = threadKeyOf(intent.thread);
    if (addFollowUp(key, text, { attachments, intent })) {
      toast("Queued (#" + bucket(key).items.length + ")");
      return;
    }
    if (text) {
      draft.value = text;
      draft.dispatchEvent(new Event("input", { bubbles: true }));
    }
    toast("Queue is full (" + MAX_QUEUED_FOLLOWUPS + ") · message kept in the composer");
  }
  altBtn.addEventListener("click", () => {
    if (attachmentsUploadingNow()) return;
    if (isT3RunHere()) {
      if (isFullAccessT3()) sendFallbackQueue(() => window.__fwSendT3?.("queue"));
      else window.__fwSendT3?.(sendMode === "steer" ? "queue" : "steer");
      return;
    }
    const text = draft.value.trim();
    if (!text) return;
    if (effectiveMode() === "queue" && isRunHere() && typeof window.__fwOrchSteer === "function"
        && !window.__fwOrchIsPreparingHere?.()) {
      window.__fwOrchSteer(text);
    } else if (!hasAttachmentsNow()) queueDraft(captureIntent(), takeDraft());
    refresh();
  });

  form.addEventListener("submit", (ev) => {
    if (!isRunActive() || window.__fwCurrentT3?.()) return;
    const destination = window.__fwSelectedDestination?.();
    if (destination && destination.mainThreadId !== window.__fwActiveChatThreadId) return;
    const hasAttach = hasAttachmentsNow();
    const hasText = Boolean((draft.value || "").trim());
    if (!hasText && !hasAttach) return;
    if (hasAttach && attachmentsUploadingNow()) {
      ev.preventDefault();
      ev.stopImmediatePropagation();
      toast("Wait for the attachments to finish uploading");
      return;
    }
    // Steering (Steer, or Auto for a short follow-up) falls through to the composer's steer handler.
    if (!hasAttach && isRunHere() && effectiveMode() === "steer") return;
    ev.preventDefault();
    ev.stopImmediatePropagation();
    if (bucket(currentKey()).items.length >= MAX_QUEUED_FOLLOWUPS) {
      toast("Queue is full (" + MAX_QUEUED_FOLLOWUPS + ") · message kept in the composer");
      return;
    }
    const intent = captureIntent();
    const attachments = hasAttach && typeof window.__fwTakeComposerAttachments === "function"
      ? window.__fwTakeComposerAttachments()
      : [];
    if (!hasText && !attachments.length) return;
    queueDraft(intent, takeDraft(), attachments);
  }, true);
  draft.addEventListener("input", render);
  // Ctrl+Enter (Cmd+Enter on a Mac) steers the running turn in any send mode. Otherwise Enter decides.
  draft.addEventListener("keydown", (ev) => {
    if (ev.key !== "Enter" || !(ev.ctrlKey || ev.metaKey) || ev.shiftKey || ev.isComposing || ev.keyCode === 229) return;
    const t3Here = isT3RunHere();
    if (!t3Here) {
      const destination = window.__fwSelectedDestination?.();
      if (!isRunHere() || window.__fwOrchIsPreparingHere?.() || hasAttachmentsNow() || window.__fwCurrentT3?.()
          || typeof window.__fwOrchSteer !== "function"
          || (destination && destination.mainThreadId !== window.__fwActiveChatThreadId)) return;
    }
    ev.preventDefault();
    ev.stopImmediatePropagation();
    if (ev.repeat) return;
    const text = draft.value.trim();
    if (t3Here) window.__fwSendT3?.("steer");
    else if (text) window.__fwOrchSteer(text);
  }, true);

  window.addEventListener("fw:orch-turn-stopped", (ev) => {
    const key = threadKeyOf(ev.detail && ev.detail.threadKey);
    bucket(key).paused = true;
    bucket(key).pauseReason = "";
    persist();
    refresh();
  });
  window.addEventListener("fw:orch-turn-ended", (ev) => {
    const d = (ev && ev.detail) || {};
    const key = threadKeyOf(d.threadKey);
    if (d.promptId) {
      endedPrompts.add(d.promptId);
      if (endedPrompts.size > MAX_TRACKED_PROMPTS) endedPrompts.delete(endedPrompts.values().next().value);
    }
    if (d.stopped) {
      bucket(key).paused = true;
      bucket(key).pauseReason = "";
    }
    persist();
    refresh();
    Promise.resolve(d.promptId ? sweep(d.promptId, key, d.drainedSteers, d.ackRequired) : null).finally(scheduleDrain);
  });

  function hasQueuedItems() {
    if (pendingSweeps.size > 0) return true;
    for (const t of Object.values(store.threads)) {
      if (t && Array.isArray(t.items) && t.items.length > 0) return true;
    }
    return false;
  }
  function needsActivePoll() {
    return isRunActive() || isT3RunHere() || hasQueuedItems();
  }
  let runPollTimer = null;
  function stopRunPoll() {
    if (runPollTimer !== null) {
      if (typeof window.clearTimeout === "function") window.clearTimeout(runPollTimer);
      runPollTimer = null;
    }
  }
  function scheduleRunPoll() {
    if (runPollTimer !== null || document.hidden || !needsActivePoll()) return;
    if (typeof window.setTimeout !== "function") return;
    runPollTimer = window.setTimeout(() => {
      runPollTimer = null;
      if (document.hidden) return;
      window.__fwSideChat?.sync();
      render();
      tryDrain();
      if (needsActivePoll()) scheduleRunPoll();
    }, RUN_STATE_POLL_MS);
  }
  function onStateChange() {
    window.__fwSideChat?.sync();
    render();
    tryDrain();
    if (needsActivePoll()) scheduleRunPoll();
    else stopRunPoll();
  }
  window.addEventListener("fw:orch-turn-started", onStateChange);
  window.addEventListener("fw:active-thread-changed", onStateChange);
  if (typeof document.addEventListener === "function") {
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) stopRunPoll();
      else onStateChange();
    });
  }

  window.__fwSteerQueueMode = () => effectiveMode();
  window.__fwSteerQueuePref = () => sendMode;
  window.__fwSteerQueue = {
    isFullAccessT3, showT3QueueFallback, clearT3QueueFallback,
    fallbackToken: () => fallbackChat?.token ?? null,
    addFollowUp, addLateSteer, rememberSteer, matchesReceipt, trackSteer, sweep, currentKey, isRunHere,
    render: () => { render(); if (needsActivePoll()) scheduleRunPoll(); else stopRunPoll(); },
    tryDrain, onStateChange, isPolling: () => runPollTimer !== null
  };
