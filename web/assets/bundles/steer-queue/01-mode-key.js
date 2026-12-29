(function () {
  "use strict";
  // T3-style follow-ups while a turn runs: Enter steers or queues (per Steer | Queue | Auto toggle), the
  // other action is one click away, and queued messages drain FIFO per thread when the active turn finishes.
  const MODE_KEY = "fw_send_mode_v1";
  const SEND_MODES = ["steer", "queue", "auto"];
  // Auto steers short single-line follow-ups and queues longer / multi-line prompts.
  const AUTO_STEER_MAX_CHARS = 160;
  const STEER_TITLE = "Send this message into the running turn (Ctrl+Enter)";
  const AUTO_HINT = "Auto · steers short follow-ups, queues longer tasks";
  const STORE_KEY = "fw_followup_queue_v1";
  const DEFAULT_THREAD_KEY = "main";
  const MAX_QUEUED_FOLLOWUPS = 16;
  const MAX_TRACKED_PROMPTS = 32;
  const RUN_STATE_POLL_MS = 400;
  const DRAIN_SETTLE_MS = 350;
  const form = document.getElementById("orchForm") || document.getElementById("orchCompose");
  const draft = document.getElementById("orchDraft");
  const card = form && form.querySelector(".orch-compose-card");
  if (!form || !draft || !card) return;

  let sendMode = "auto";
  try {
    const saved = localStorage.getItem(MODE_KEY);
    if (SEND_MODES.includes(saved)) sendMode = saved;
  } catch (_) {}

  // threads: { [threadKey]: { items: [{ id, text, steerId }], paused } }
  let store = { threads: {} };
  try {
    const raw = JSON.parse(sessionStorage.getItem(STORE_KEY) || "null");
    if (raw && raw.threads && typeof raw.threads === "object") store = raw;
  } catch (_) {}
  // A reload loses the turn these were queued behind: restore them paused so the user decides.
  Object.keys(store.threads).forEach((key) => {
    const t = store.threads[key];
    if (!t || !Array.isArray(t.items)) delete store.threads[key];
    else if (t.items.length) t.paused = true;
  });
  const seenSteerIds = new Set();
  for (const t of Object.values(store.threads)) {
    for (const item of t.items) if (item?.steerId) seenSteerIds.add(item.steerId);
  }
  const pendingSweeps = new Map();
  // Steer receipts and turn-end drains can arrive in either order, after navigation.
  const steerIntents = new Map();
  function captureIntent() {
    const snapshot = window.__fwComposerSnapshot?.(true);
    return { thread: snapshot?.thread ?? String(window.__fwActiveChatThreadId || ""), route: snapshot?.route };
  }
  function matchesReceipt(data, target, requestId) {
    const steer = data?.steer;
    return !!target && !!requestId && steer?.target_id === target && steer.requestId === requestId &&
      typeof steer.id === "string" && !!steer.id.trim() && ["active_turn", "next_turn"].includes(data.delivery);
  }
  function rememberSteer(promptId, key, requestId) {
    const intent = captureIntent();
    if (promptId && requestId && threadKeyOf(intent.thread) === threadKeyOf(key)) {
      steerIntents.set(requestId, { promptId, intent });
      if (steerIntents.size > MAX_TRACKED_PROMPTS * MAX_QUEUED_FOLLOWUPS) {
        steerIntents.delete(steerIntents.keys().next().value);
      }
    }
    return intent;
  }
  function matchesIntent(key, item) {
    const now = captureIntent();
    if (window.__fwCurrentT3?.() || !now.thread || now.thread !== key ||
        item.intent?.thread !== now.thread || item.intent.route !== now.route) {
      const t = bucket(key);
      t.paused = true;
      t.pauseReason = "route";
      persist();
      refresh();
      toast("Queue paused. Restore the original thread and composer settings before resuming.");
      return false;
    }
    return true;
  }
  const SWEEP_REQUEST_MS = 12000;
  const SWEEP_RETRY_MS = 1000;
  const MAX_SWEEP_RETRY_MS = 30000;
  const MAX_STEER_ACK_IDS = 16;
  const endedPrompts = new Set();
  let itemSeq = 0;
  const drainingThreads = new Set();
  const delivering = new Set();
  const queuedAttachments = new Map();
  let lastRenderSig = "";

  function persist() {
    try {
      const keep = {};
      Object.keys(store.threads).forEach((key) => {
        const t = store.threads[key];
        if (t && (t.items.length || t.paused)) keep[key] = t;
      });
      store.threads = keep;
      if (Object.keys(keep).length) sessionStorage.setItem(STORE_KEY, JSON.stringify(store));
      else sessionStorage.removeItem(STORE_KEY);
      return true;
    } catch (_) { return false; }
  }
  function threadKeyOf(raw) {
    return String(raw || "") || DEFAULT_THREAD_KEY;
  }
  function currentKey() {
    return threadKeyOf(window.__fwActiveChatThreadId);
  }
  function bucket(key) {
    const k = threadKeyOf(key);
    if (!store.threads[k]) store.threads[k] = { items: [], paused: false };
    return store.threads[k];
  }
  function newItem(text, steerId, attachmentMeta) {
    itemSeq += 1;
    if (steerId) seenSteerIds.add(steerId);
    const item = { id: "fq_" + Date.now().toString(36) + "_" + itemSeq, text, steerId: steerId || "" };
    if (Array.isArray(attachmentMeta) && attachmentMeta.length) item.attachmentMeta = attachmentMeta;
    return item;
  }
  function hasAttachmentsNow() {
    return Boolean(window.__fwHasComposerAttachments?.());
  }
  function attachmentsUploadingNow() {
    return Boolean(window.__fwAttachmentsUploading?.());
  }
  function formatAttachmentSummary(meta) {
    if (!Array.isArray(meta) || !meta.length) return "";
    return meta.length === 1 ? ("📎 " + (meta[0]?.name || "file")) : ("📎 " + meta.length + " files");
  }
  function hasMissingAttachments(entry) {
    return Boolean(entry?.attachmentMeta?.length) && !(queuedAttachments.get(entry.id)?.length);
  }
  // Follow-ups queue behind the turn of the thread on screen only; other threads' turns never hold them back.
  function isRunActive() {
    if (typeof window.__fwOrchIsRunningHere === "function") return window.__fwOrchIsRunningHere();
    if (typeof window.__fwOrchIsRunning === "function") return window.__fwOrchIsRunning();
    return Boolean(document.getElementById("fwOrchWorkingBubble"));
  }
  function isRunHere() {
    if (typeof window.__fwOrchIsRunningHere === "function") return window.__fwOrchIsRunningHere();
    if (!isRunActive()) return false;
    const runKey = String(window.__fwOrchRunningThreadId || "") || "__main__";
    return runKey === currentKey();
  }
  function isT3RunHere() {
    return Boolean(window.__fwT3RunningHere?.());
  }
  function toast(msg) {
    if (typeof window.showToast === "function") window.showToast(msg);
  }
  // Effective action for a message sent while a turn runs: "steer" or "queue".
  function effectiveMode(text) {
    if (!isRunHere() || window.__fwOrchIsPreparingHere?.()) return "queue";
    if (hasAttachmentsNow()) return "queue";
    if (sendMode !== "auto") return sendMode;
    if (typeof window.__fwOrchSteer !== "function") return "queue";
    const clean = String(text == null ? draft.value : text).trim();
    return clean.length <= AUTO_STEER_MAX_CHARS && !clean.includes("\n") ? "steer" : "queue";
  }

  const bar = document.createElement("div");
  bar.className = "fw-sq-bar";
  bar.id = "fwSteerQueueBar";
  const qHead = document.createElement("div");
  qHead.className = "fw-sq-head";
  const qTitle = document.createElement("span");
  qTitle.className = "fw-sq-title";
  const qResume = document.createElement("button");
  qResume.type = "button";
  qResume.className = "fw-sq-mini";
  qResume.textContent = "Resume queue";
  qHead.append(qTitle, qResume);
  const qList = document.createElement("div");
  qList.className = "fw-sq-queue";
  qList.id = "fwQueuedPromptsList";
  const row = document.createElement("div");
  row.className = "fw-sq-row";
  const seg = document.createElement("div");
  seg.className = "fw-sq-seg";
  seg.setAttribute("role", "group");
  seg.setAttribute("aria-label", "While working, Enter will");
  const modeButtons = [];
  function makeModeButton(mode, className) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = className;
    btn.dataset.fwSendMode = mode;
    btn.textContent = mode === "steer" ? "Steer" : mode === "queue" ? "Queue" : "Auto";
    btn.addEventListener("click", () => setMode(mode));
    modeButtons.push(btn);
    return btn;
  }
  seg.append(...SEND_MODES.map((m) => makeModeButton(m, "fw-sq-btn")));
  const hint = document.createElement("span");
  hint.className = "fw-sq-hint mono";
  const altBtn = document.createElement("button");
  altBtn.type = "button";
  altBtn.className = "fw-sq-mini fw-sq-alt";
  row.append(seg, hint, altBtn);
  bar.append(qHead, qList, row);
  form.insertBefore(bar, card);

  // Same control in the composer's tools popover so it can be set before any turn is running.
  const toolsMenu = document.getElementById("orchToolsMenu");
  const settingsHint = document.createElement("span");
  settingsHint.className = "fw-sq-setting-hint";
  if (toolsMenu) {
    const setting = document.createElement("div");
    setting.className = "fw-sq-setting";
    setting.id = "fwMainConsoleSendMode";
    const lbl = document.createElement("span");
    lbl.className = "fw-sq-setting-label";
    lbl.textContent = "Main Console Send Mode";
    const group = document.createElement("div");
    group.className = "fw-ov-pill-group";
    group.setAttribute("role", "group");
    group.setAttribute("aria-label", "Main Console Send Mode");
    group.append(...SEND_MODES.map((m) => makeModeButton(m, "fw-sq-setting-btn")));
    setting.append(lbl, group, settingsHint);
    toolsMenu.appendChild(setting);
  }

  function render() {
    const key = currentKey();
    const t = store.threads[key] || { items: [], paused: false };
    const running = isRunActive();
    const runHere = isRunHere();
    const hasText = Boolean((draft.value || "").trim());
    const hasAttach = hasAttachmentsNow();
    const uploading = attachmentsUploadingNow();
    const effective = effectiveMode();
    const preparing = window.__fwOrchIsPreparingHere?.();
    const t3Here = isT3RunHere();
    const fullAccess = t3Here && isFullAccessT3();
    const fallback = activeT3Fallback() && mounted === bar;
    const sig = [
      key, t3Here, fullAccess, fallback, running, runHere, preparing, hasText, hasAttach, uploading, sendMode, effective,
      t.paused, t.pauseReason || "",
      t.items.map((i) => i.id + ":" + (delivering.has(i.id) ? 1 : 0) + ":" + (hasMissingAttachments(i) ? 1 : 0)).join(",")
    ].join("|");
    if (sig === lastRenderSig) return;
    lastRenderSig = sig;

    bar.hidden = !fallback && !running && !t3Here && !t.items.length;
    row.hidden = !running && !t3Here;
    modeButtons.forEach((btn) => {
      const on = btn.dataset.fwSendMode === sendMode;
      btn.classList.toggle("is-active", on);
      btn.setAttribute("aria-pressed", String(on));
    });
    settingsHint.textContent = sendMode === "steer"
      ? "Steer · Enter steers the running turn"
      : sendMode === "queue"
        ? "Queue · Enter queues the message after the turn"
        : AUTO_HINT;
    if (fullAccess) {
      hint.textContent = sendMode === "steer" ? "Full-access T3 · Steer unavailable (Queue works)"
        : sendMode === "auto" ? "Auto · T3 queues on full-access" : "Enter queues after this turn";
      settingsHint.textContent = hint.textContent;
    } else if (t3Here && sendMode === "auto") {
      hint.textContent = "Auto · T3 steers or queues";
    } else if (!runHere && !t3Here) {
      hint.textContent = hasAttach
        ? "Another thread is running · attachments queue here"
        : "Another thread is running · Enter queues here";
    } else if (preparing) {
      hint.textContent = "Starting turn ? Enter queues here";
    } else if (hasAttach) {
      hint.textContent = uploading
        ? "Uploading attachments…"
        : "Attachments queue for the next turn";
    } else if (sendMode === "auto") {
      hint.textContent = AUTO_HINT;
    } else {
      hint.textContent = sendMode === "steer"
        ? "Enter steers the running turn"
        : "Enter queues after this turn";
    }
    const canSteerFn = typeof window.__fwOrchSteer === "function" && !preparing;
    if (fullAccess) {
      altBtn.hidden = fallback || sendMode === "queue";
      altBtn.textContent = "Send as Queue";
      altBtn.title = "Queue this message for after the current turn";
      altBtn.disabled = uploading || (!hasText && !hasAttach);
    } else if (t3Here) {
      const altSteers = sendMode !== "steer";
      altBtn.hidden = false;
      altBtn.textContent = altSteers ? "Steer now ↪" : "Queue instead";
      altBtn.title = altSteers ? STEER_TITLE : "Run this message after the turn finishes";
      altBtn.disabled = uploading || (!hasText && !hasAttach);
    } else if (hasAttach) {
      const canSteerTextOnly = runHere && hasText && canSteerFn && !uploading;
      altBtn.hidden = !canSteerTextOnly;
      altBtn.textContent = "Steer text only ↪";
      altBtn.title = "Send only the text into the running turn and keep attachments in the composer";
      altBtn.disabled = !canSteerTextOnly;
    } else {
      const altSteers = runHere && effective === "queue" && canSteerFn;
      altBtn.hidden = !runHere || preparing;
      altBtn.textContent = altSteers ? "Steer now ↪" : "Queue instead";
      altBtn.title = altSteers ? STEER_TITLE : "Run this message after the turn finishes";
      altBtn.disabled = !hasText;
    }

    qHead.hidden = !t.items.length;
    const needsReattach = t.pauseReason === "reattach" || t.items.some(hasMissingAttachments);
    const reason = needsReattach ? "re-attach file before resuming"
      : t.pauseReason === "route" ? "restore original thread and composer settings"
      : t.items.some(i => i.failed) ? "delivery unconfirmed · check thread before resuming" : "paused";
    qTitle.textContent = t.paused
      ? ("Queued messages (" + t.items.length + ") · " + reason)
      : "Queued messages (" + t.items.length + ")";
    qResume.hidden = !t.paused;
    qList.replaceChildren();
    t.items.forEach((entry, idx) => {
      const item = document.createElement("div");
      item.className = "fw-sq-item";
      const lbl = document.createElement("span");
      lbl.className = "fw-sq-item-text";
      const attachSummary = formatAttachmentSummary(entry.attachmentMeta);
      const missing = hasMissingAttachments(entry);
      const display = [entry.text, attachSummary, missing ? "(re-attach file)" : ""].filter(Boolean).join(" · ");
      lbl.textContent = (idx + 1) + ". " + (entry.steerId ? "↪ " : "") + display;
      lbl.title = display;
      const acts = document.createElement("span");
      acts.className = "fw-sq-item-actions";
      const sendNow = document.createElement("button");
      sendNow.type = "button";
      sendNow.className = "fw-sq-mini";
      const hasEntryAttach = Boolean(entry.attachmentMeta?.length);
      sendNow.textContent = (runHere && !hasEntryAttach) ? "Send now (Steer)" : "Send now";
      sendNow.disabled = idx !== 0 || delivering.has(entry.id) || missing || (running && (preparing || !runHere || hasEntryAttach));
      if (delivering.has(entry.id)) sendNow.textContent = "Sending…";
      sendNow.addEventListener("click", () => sendItemNow(key, entry.id));
      const rm = document.createElement("button");
      rm.type = "button";
      rm.className = "fw-sq-mini";
      rm.textContent = "×";
      rm.disabled = delivering.has(entry.id);
      rm.setAttribute("aria-label", "Remove queued message");
      rm.addEventListener("click", () => removeItem(key, entry.id));
      acts.append(sendNow, rm);
      item.append(lbl, acts);
      qList.appendChild(item);
    });
  }
  function refresh() {
    lastRenderSig = "";
    render();
    draft.dispatchEvent(new Event("input", { bubbles: true }));
  }

  function takeItem(key, itemId) {
    const t = bucket(key);
    const idx = t.items.findIndex((i) => i.id === itemId);
    if (idx < 0) return null;
    const [picked] = t.items.splice(idx, 1);
    persist();
    return picked;
  }
  function removeItem(key, itemId) {
    if (delivering.has(itemId)) return;
    const removed = takeItem(key, itemId);
    const released = queuedAttachments.get(itemId);
    if (released) {
      queuedAttachments.delete(itemId);
      window.__fwReleaseAttachments?.(released);
    }
    const t = bucket(key);
    if (!t.items.some(hasMissingAttachments)) {
      t.pauseReason = "";
      persist();
    }
    if (removed?.sideId) window.__fwSideChat?.update(key, removed.sideId, "Draft");
    refresh();
  }
  async function sendItemNow(key, itemId) {
    if (window.__fwHasComposerAttachments?.()) {
      toast("Finish the attachment draft before sending a queued message");
      return;
    }
    const picked = bucket(key).items[0];
    if (picked?.id !== itemId || delivering.has(itemId) || key !== currentKey() || !matchesIntent(key, picked)) return;
    if (hasMissingAttachments(picked)) {
      toast("Re-attach file before resuming");
      return;
    }
    if (!isRunActive()) return runFollowUp(key, picked);
    if (!isRunHere() || picked.attachmentMeta?.length) return;
    if (window.__fwOrchIsPreparingHere?.()) return;
    // A turn-end drain can beat the POST response. Keep the exact target on
    // the original item until either response accounts for this operation.
    picked.steerPromptId = window.__fwWorkingTurn?.promptId;
    delivering.add(itemId);
    persist();
    refresh();
    let accepted;
    try {
      accepted = picked.sideId
        ? await window.__fwSideChat?.steer(key, picked.sideId)
        : await window.__fwOrchSteer?.(picked.text, picked.id);
    } catch { accepted = false; }
    finally { delivering.delete(itemId); }
    if (!bucket(key).items.includes(picked)) return;
    if (accepted) takeItem(key, itemId);
    else {
      picked.failed = true;
      bucket(key).paused = true;
      persist();
    }
    refresh();
  }

  // Both the POST and drain can recover the same queued steer. Keep its exact
  // position, and append unrelated steers behind messages already waiting.
  function placeFollowUp(t, entry, promptId, requestId) {
    const source = promptId ? t.items.findIndex(i => i.steerPromptId === promptId &&
      (i.id === requestId || (entry.sideId && i.sideId === entry.sideId))) : -1;
    if (source >= 0) {
      entry.intent = t.items[source].intent ?? entry.intent;
      t.items[source] = entry;
    } else t.items.push(entry);
  }
  function addFollowUp(threadKey, text, opts) {
    const clean = String(text || "").trim();
    const attachments = Array.isArray(opts?.attachments) ? opts.attachments.slice() : [];
    if (!clean && !attachments.length) return false;
    const steerId = (opts && opts.steerId) || "";
    if (steerId && seenSteerIds.has(steerId)) return true;
    const t = bucket(threadKey);
    // Recovered steers bypass the cap: a user's steering message is never dropped.
    if (!steerId && !opts?.recovered && t.items.length >= MAX_QUEUED_FOLLOWUPS) return false;
    const meta = attachments.map((a) => ({
      name: String((typeof a === "string" ? a : a?.name) || "file"),
      size: Number(a?.size || 0)
    }));
    const entry = newItem(clean, steerId, meta);
    entry.intent = steerId ? opts?.intent : opts?.intent ?? captureIntent();
    if (opts?.sideId) entry.sideId = opts.sideId;
    if (attachments.length) queuedAttachments.set(entry.id, attachments);
    const original = steerId && t.items.slice();
    placeFollowUp(t, entry, opts?.promptId, opts?.requestId);
    if (!persist() && steerId) {
      t.items = original;
      queuedAttachments.delete(entry.id);
      seenSteerIds.delete(steerId);
      return false;
    }
    refresh();
    scheduleDrain();
    return true;
  }
  function addLateSteer(promptId, threadKey, text, steerId, sideId, requestId) {
    const original = steerIntents.get(requestId);
    const intent = original?.promptId === promptId ? original.intent : undefined;
    const saved = addFollowUp(threadKey, text, { steerId, sideId, requestId, promptId, intent });
    // Keep the message across empty drains. Only the daemon can request an acknowledgement.
    return sweep(promptId, threadKey, saved ? [] : [{ id: steerId, message: text, requestId }]);
  }
  function trackSteer(promptId, threadKey, steerId) {
    if (!promptId || !steerId) return;
    // The turn ended while this steer was in flight: recover it right away.
    if (endedPrompts.has(promptId)) sweep(promptId, threadKey);
  }
