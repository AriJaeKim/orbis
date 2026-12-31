
(function initMessageBubbles() {
  "use strict";
  const row = document.getElementById("fwMessageBubblesRow");
  const toggle = document.getElementById("fwMessageBubblesToggle");
  const status = document.getElementById("fwMessageBubblesStatus");
  const floatBtn = document.getElementById("fwFloatMessageBubble");
  const test = document.getElementById("fwTestMessageBubble");
  const pop = document.getElementById("orchMessageBubble");
  const settings = document.getElementById("orchReplySettings");
  const title = document.getElementById("orchPageTitle");
  const maxTextChars = 1024;
  const maxLabelChars = 80;
  const maxReplyKeys = 512;
  function activeThread() {
    return document.querySelector("#orchStream > [data-inspected-thread]")?.dataset.inspectedThread
      || window.__fwActiveChatThreadId;
  }
  const seen = new Set();
  const cursors = new Map();
  let startedAtMs = Date.now();
  let enabled = false;
  function canUse() {
    try { return window.FleetWatchAndroid?.canUseMessageBubbles?.() === true; }
    catch (_) { return false; }
  }
  function sync() {
    const bridge = window.FleetWatchAndroid;
    row.hidden = typeof bridge?.getMessageBubblesEnabled !== "function";
    const wasEnabled = enabled;
    enabled = !row.hidden && bridge.getMessageBubblesEnabled() === true;
    if (enabled !== wasEnabled) {
      cursors.clear();
      startedAtMs = Date.now();
    }
    toggle.setAttribute("aria-checked", String(enabled));
    if (floatBtn) floatBtn.disabled = !enabled;
    test.disabled = !enabled;
    const ready = enabled && canUse();
    window.__fwMessageBubblePoll.active = ready;
    status.textContent = !enabled ? "Off · Show replies in Android notifications and floating chats."
      : ready ? "On · New replies can appear over other apps." : "On · Test Bubble to check Android permissions.";
    settings.hidden = !activeThread();
    pop.hidden = !ready || settings.hidden;
  }
  toggle.addEventListener("click", () => {
    window.FleetWatchAndroid?.setMessageBubblesEnabled(!enabled);
    sync();
  });
  if (floatBtn) floatBtn.addEventListener("click", () => { window.FleetWatchAndroid?.floatAsBubble?.(); sync(); });
  test.addEventListener("click", () => { window.FleetWatchAndroid?.testMessageBubble(); sync(); });
  window.addEventListener("fleetwatchandroidready", sync);
  window.addEventListener("focus", sync);
  document.addEventListener("visibilitychange", () => { if (!document.hidden) sync(); });
  settings.addEventListener("click", () => window.fwReplySettings.openChat(activeThread(), title.textContent));
  new MutationObserver(() => {
    settings.hidden = !activeThread();
    pop.hidden = !enabled || settings.hidden || !canUse();
  }).observe(title, { childList: true });

  function remember(key) {
    seen.add(key);
    if (seen.size > maxReplyKeys) seen.delete(seen.values().next().value);
  }

  function post(threadId, label, sender, text, replyId, projectId, autoFloat = false) {
    const manual = replyId == null;
    if (!enabled || !threadId || typeof text !== "string" || !text.trim()) return false;
    const key = JSON.stringify([threadId, replyId]);
    if (!manual && seen.has(key)) return false;
    if (!manual && window.resolveNotifyBubblePolicy?.({ threadId, projectId }).bubbles === false) {
      // A later poll can contain this same reply after a mute has been lifted.
      remember(key);
      return false;
    }
    if (!canUse()) return false;
    try {
      const bubbleSender = manual ? String(sender || "Orbis") : [label && label !== threadId ? label : "", sender || "Orbis"].filter(Boolean).join(" · ");
      const accepted = window.FleetWatchAndroid.notifyMessageBubble(JSON.stringify({
        threadId: manual ? threadId : "main-console", title: (manual ? String(label || threadId) : "Main Console").slice(0, maxLabelChars),
        sender: bubbleSender.slice(0, maxLabelChars), text: text.trim().slice(0, maxTextChars),
        autoExpand: manual || document.hidden || autoFloat, ...(manual ? { manual: true } : {})
      }));
      if (!manual && accepted) remember(key);
      return accepted;
    } catch (_) { return false; }
  }
  pop.addEventListener("click", () => {
    const tid = activeThread();
    const last = Array.from(document.querySelectorAll('#orchStream .orch-entry[data-kind="assistant"]'))
      .reverse().find(el => el.dataset.streaming !== "true" && (!el.dataset.replyThread || el.dataset.replyThread === tid));
    const text = last?.dataset.rawMessage || title.textContent;
    if (!post(tid, title.textContent, last?.querySelector("strong")?.textContent, text, null)) {
      window.showToast?.("Check Message Bubbles in Phone Settings");
    }
  });

  window.addEventListener("fw:orch-prompt-finished", ({ detail: d }) => {
    if (!enabled || !d?.ok || d.handled || d.partial || !d.threadId || !(d.messageId || d.promptId)) return;
    const thread = window.__fwAllThreads?.find(t => (t.thread_id || t.id) === d.threadId);
    const projectId = d.projectId || d.project_id || window.fwReplySettings?.projectFor(d.threadId, d.project ? d : thread);
    post(d.threadId, thread?.title, d.model || d.provider, d.reply, d.messageId || d.promptId, projectId);
  });

  // Observe the existing polls. Establish a baseline before notifying and ignore older snapshots.
  window.__fwMessageBubblePoll = (threads, adhoc = false) => {
    if (!enabled) return;
    const previous = cursors.get(adhoc);
    const next = new Map();
    for (const t of threads) {
      const id = t?.thread_id || t?.id;
      if (!id || t.archived) continue;
      if (!adhoc && !Array.isArray(t.messages)) {
        // Not read yet. Keep the baseline so the first read cannot repeat old replies.
        if (previous?.has(id)) next.set(id, previous.get(id));
        continue;
      }
      const messages = adhoc ? [{ id: t.reply_id || (t.reply ? `${id}:${t.finished_at_ms || t.updated_at_ms || t.completed_at || t.updated_at || t.reply.length}` : id),
        role: "assistant", content: t.reply, status: t.status, created_at: t.completed_at || t.updated_at, finishedAtMs: t.finished_at_ms }] : (Array.isArray(t.messages) ? t.messages : []);
      const old = previous?.get(id);
      const completed = messages.filter(m => m?.role === "assistant" && !m.partial && !m.streaming
        && !/^(error|cancelled|canceled|aborted|interrupted)$/i.test(m.finish_reason || "")
        && (!m.status || /^(completed|finished|done|success|ok)$/i.test(m.status))
        && (m.id || m.message_id) && m.content);
      const last = completed.at(-1);
      next.set(id, last ? (last.id || last.message_id) : null);
      if (!last || !previous || next.get(id) === old) continue;
      const index = old ? completed.findIndex(m => (m.id || m.message_id) === old) : -1;
      for (const m of completed.slice(index + 1)) {
        const completedAtMs = m.finishedAtMs ?? Date.parse(m.created_at);
        if (index < 0 && old !== null && !(completedAtMs >= startedAtMs)) continue;
        post(id, t.title || (adhoc && t.prompt_preview ? "Ad-Hoc: " + t.prompt_preview : t.prompt_preview), m.model || t.model || t.provider, m.content, m.id || m.message_id,
          window.fwReplySettings?.projectFor(id, t), adhoc);
      }
    }
    cursors.set(adhoc, next);
  };
  sync();
})();
