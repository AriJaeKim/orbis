  function t3WakeMarkup(content) {
    const text = content.trimStart();
    const update = text.match(/^Update on pull request #(\d+)\b/i);
    const merge = text.match(/^Pull request #(\d+) was merged into\b/i);
    let summary;
    if (update) summary = "PR #" + update[1] + " update";
    else if (merge) summary = "PR #" + merge[1] + " merged";
    else if (/^Delegated task node:delegated-task:\S+/i.test(text)) {
      const header = text.split("\n", 1)[0].replace(/\r$/, "");
      const paren = header.match(/^Delegated task node:delegated-task:\S+\s+\((.+)\)\s+in child thread\b/i)?.[1];
      const rawTitle = paren || header.match(/"([^"]+)"/)?.[1] || text.match(/^Title:[ \t]*(.+)$/im)?.[1] || "";
      let title = rawTitle.replace(/\s+/g, " ").trim();
      if (/command%3a|node:delegated-task:/i.test(title)) title = "";
      if (title.length > 72) title = title.slice(0, 71).trimEnd() + "…";
      const status = header.match(/\[(completed|finished|failed|cancelled|canceled|blocked)\]/i)
        || (paren ? header.replace(paren, "") : header).match(/\b(completed|finished|failed|cancelled|canceled|blocked)\b/i);
      summary = "Delegate " + (status ? status[1].toLowerCase() : "update");
      if (title) summary += " \u00b7 " + title;
      let child = header.match(/\bin child thread\s+(thread:\S+)/i)?.[1] || "";
      child = child.replace(/[:\]\[),.;]+$/, "");
      if (!/^thread:[^\s<>"'`]{1,200}$/.test(child)) child = "";
      if (child) {
        const link = '<button type="button" class="fw-t3-wake-link" data-t3-thread-id="' + esc(child) +
          '" data-t3-thread-title="' + esc(title || child) + '">Open thread \u2197</button>';
        return '<details class="fw-t3-wake"><summary><span class="fw-t3-wake-title">' + esc(summary) +
          '</span>' + link + '</summary>' + esc(content) + '</details>';
      }
    } else return "";
    return '<details class="fw-t3-wake"><summary>' + esc(summary) + '</summary>' + esc(content) + '</details>';
  }

  // One delegated handler per stream: the link opens the child T3 thread without toggling the <details>.
  function bindT3WakeLinks(el) {
    if (!el || el.__fwT3WakeBound || typeof el.addEventListener !== "function") return;
    el.__fwT3WakeBound = true;
    el.addEventListener("click", (event) => {
      const link = event.target && event.target.closest && event.target.closest(".fw-t3-wake-link");
      if (link) {
        event.preventDefault();
        event.stopPropagation();
        const id = link.getAttribute("data-t3-thread-id");
        if (!id) return;
        loadThread("t3:" + id, null, { id, title: link.getAttribute("data-t3-thread-title") || id, model: "T3" });
        return;
      }
    });
  }

  const T3_TRANSCRIPT_CACHE_LIMIT = 16;
  const T3_TRANSCRIPT_CACHE_CHARS = 512 * 1024;
  const t3Transcripts = new Map();
  function forgetT3Transcript(id) {
    t3Transcripts.delete(id);
    const chat = currentT3();
    if (chat?.id !== id) return;
    // Keep the T3 destination selected until navigation. A late pager,
    // expansion or send must not resurrect the deleted transcript.
    chat.removed = true;
    chat.ranges = [];
    chat.messages = [];
    chat.expanded?.clear();
    chat.etag = chat.snapshot = chat.tail = null;
    activeChatStream().textContent = "This T3 thread was deleted or is no longer available.";
    if (srcTagEl) srcTagEl.textContent = "T3 · Unavailable";
  }
  function t3HistoryPage(data) {
    if (!Array.isArray(data.messages)) throw new Error("Missing T3 transcript");
    return { messages: data.messages, before: typeof data.next_before_id === "string" && data.next_before_id || null };
  }

  // A live poll can move the ten-message window while an older page is
  // loading. Keep contiguous ranges, newest first, until the cursor bridges
  // any gap. Within overlaps the newer read of the live tail wins.
  function mergeT3History(ranges) {
    const result = [];
    for (const page of ranges) {
      const tail = result.at(-1);
      if (!tail) { result.push(page); continue; }
      if (!tail.before) break;
      const boundary = page.messages.findIndex(m => historyId(m) === tail.before);
      if (boundary < 0) { result.push(page); continue; }
      result[result.length - 1] = {
        messages: joinHistory(page.messages.slice(0, boundary), tail.messages), before: page.before
      };
    }
    return result;
  }

  function t3HistoryBar(chat, stream) {
    const before = chat.ranges[0].before;
    if (!before) return;
    const boundary = chat.ranges.length > 1 && Array.from(stream.children).find(row => row.dataset.replyId === before);
    historyBar(stream, () => loadEarlierT3(chat, before), false, boundary);
  }

  async function loadEarlierT3(chat, before) {
    if (currentT3() !== chat || chat.removed || chat.paging || chat.ranges[0].before !== before) return;
    chat.paging = true;
    try {
      const url = chat.path + "?max_chars=" + T3_MESSAGE_PAGE_CHARS + "&before_id=" + encodeURIComponent(before);
      const data = await readHistory(chat.signal, signal => t3Request(url, null, signal));
      if (currentT3() !== chat || chat.removed) return;
      const page = t3HistoryPage(data);
      if (page.before === before) throw new Error("Stalled T3 cursor");
      const index = chat.ranges.findIndex(p => p.before === before);
      if (index < 0) return;
      const ranges = chat.ranges.slice();
      const tail = ranges[index];
      ranges[index] = { messages: joinHistory(page.messages, tail.messages), before: page.before };
      chat.ranges = mergeT3History(ranges);
      chat.paged = true;
      paintT3History(chat, true);
    } catch (error) {
      if (currentT3() !== chat) return;
      if (error.message === "cursor_expired") {
        chat.paging = chat.paged = false;
        return refreshNativeT3(chat, true);
      }
      throw error;
    } finally {
      chat.paging = false;
    }
  }

  function paintT3History(chat, prepend = false) {
    const data = chat.tail;
    const messages = chat.ranges.slice().reverse().flatMap(p => p.messages).map(m => t3ExpandedMessage(chat, m));
    const snapshot = JSON.stringify([messages, chat.ranges[0].before, data.traces || [], data.subagents || [],
      data.subagents_total ?? null, data.subagents_truncated === true,
      data.subthread_running ?? null, data.subthreads_next_cursor ?? null, chat.thread.parent_thread_id, data.detached === true]);
    if (chat.snapshot === snapshot) return;
    const stream = activeChatStream();
    // A background refresh of a hidden page waits until it can be seen.
    if (chat.snapshot && !prepend && window.fwChatViewport?.defer(stream, "t3-history",
      () => { if (currentT3() === chat) paintT3History(chat); })) return;
    if (prepend) window.fwChatViewport?.reveal(stream);
    const restoreScroll = chat.snapshot && preserveHistoryScroll(stream, prepend);
    const restore = window.fwThreadTranscript.captureOpen(stream);
    stream.querySelector(".fw-thread-older-bar")?.remove();
    renderConversation(chat.tid, { ...chat.thread, source: chat.deliveryLabel || chat.sourceLabel }, messages,
      Array.isArray(data.subagents) ? data.subagents : [], true, data.traces,
      (message, button) => expandT3Message(chat, message, button),
      { total: data.subagents_total, truncated: data.subagents_truncated === true,
        running: data.subthread_running, next: data.subthreads_next_cursor,
        older: data.subthreads_next_cursor && (cursor => t3Request(chat.path + "?limit=1&subthreads_limit=50&subthreads_cursor=" + encodeURIComponent(cursor), null, chat.signal)
          .then(page => ({ agents: page.subagents, next: page.subthreads_next_cursor,
            total: page.subagents_total, running: page.subthread_running }))) });
    chat.messages = messages;
    reattachWorkingTurn(stream, { ...chat.work, messages }, messages.at(-1));
    t3HistoryBar(chat, stream);
    restore();
    window.fwT3Sent?.paint(chat, stream);
    if (restoreScroll) restoreScroll();
    else stream.scrollTop = stream.scrollHeight;
    chat.snapshot = snapshot;
    window.__fwSteerQueue?.render?.();
  }

  function paintNativeT3(chat, { tail, title, model, parent_thread_id, etag }) {
    const page = t3HistoryPage(tail);
    // An ID-only navigation still needs the original title and parent before
    // the first render. An unchanged refresh will leave those nodes in place.
    if (title && chat.thread.title === chat.id) chat.thread.title = title;
    chat.thread.model ||= model;
    chat.thread.parent_thread_id = Object.hasOwn(tail, "parent_thread_id")
      ? tail.parent_thread_id : chat.thread.parent_thread_id || parent_thread_id;
    chat.sourceLabel = tail.detached ? "T3 · Detached · Saved history"
      : tail.snapshot_status === "degraded" ? "T3 · Saved copy may be out of date" : "T3";
    if (srcTagEl) srcTagEl.textContent = chat.deliveryLabel || chat.sourceLabel;
    chat.ranges = chat.paged || chat.paging ? mergeT3History([page, ...chat.ranges]) : [page];
    chat.tail = tail;
    paintT3History(chat);

    // Revalidate only the exact tail we painted. Older pages and expansions
    // stay local to this selection and are never restored from the cache.
    chat.etag = etag;
    t3Transcripts.delete(chat.id);
    if (chat.snapshot.length <= T3_TRANSCRIPT_CACHE_CHARS) {
      t3Transcripts.set(chat.id, { ...chat.thread, tail, etag });
      if (t3Transcripts.size > T3_TRANSCRIPT_CACHE_LIMIT) {
        t3Transcripts.delete(t3Transcripts.keys().next().value);
      }
    }
  }

  async function refreshNativeT3(chat, force = false) {
    if (chat.removed) return;
    if (chat.loading) { chat.repaint = true; return false; }
    chat.loading = true;
    try {
      const poll = { etag: force ? null : chat.etag };
      const data = await readHistory(chat.signal, signal =>
        t3Request(chat.path + "?max_chars=" + T3_MESSAGE_PAGE_CHARS, null, signal, poll));
      if (currentT3() !== chat || chat.removed) return;
      if (data === null && poll.etag && chat.tail) {
        if (srcTagEl) srcTagEl.textContent = chat.deliveryLabel || chat.sourceLabel || "T3";
        return;
      }
      if (data?.id != null && data.id !== chat.id) throw new Error("T3 thread changed");
      paintNativeT3(chat, { tail: data, etag: poll.etag });
      if (data && data.snapshot_status !== "degraded" && typeof document !== "undefined" && !document.hidden && currentT3() === chat) {
        const rev = data.updated_at || chat.work?.updated_at || chat.thread?.updated_at || data.created_at || "";
        window.FwT3TextThreads?.controller?.confirmSeen?.(String(chat.tid), rev);
      }
    } catch (error) {
      if (currentT3() !== chat || chat.removed) return;
      if (error?.status === 404 && ["thread_deleted", "t3_thread_not_found"].includes(error.message)) {
        forgetT3Transcript(chat.id);
        return false;
      }
      if (!chat.snapshot) {
        const stream = isDockedOrch && orchStream ? orchStream : streamEl;
        stream.textContent = "T3 conversation unavailable. Retrying…";
        reattachWorkingTurn(stream, chat.work);
      } else if (srcTagEl) srcTagEl.textContent = "T3 · Refresh failed";
      return false;
    } finally {
      chat.loading = false;
      if (chat.repaint && currentT3() === chat) { chat.repaint = false; refreshNativeT3(chat, true); }
    }
  }

  // The page asks for the daemon's per-message cap. A longer message keeps truncated: true.
  const T3_MESSAGE_PAGE_CHARS = 32768;
  function t3ExpandedMessage(chat, m) {
    const mid = String(m?.message_id ?? "");
    const full = chat.expanded?.get(mid);
    if (!full) return m;
    const revision = m.content_revision;
    const verified = typeof revision === "string" && revision.length > 0 && revision === full.content_revision;
    // Older daemons can serve an explicit expansion once, but cannot validate it on later polls.
    const legacy = revision == null && full.content_revision == null;
    if ((!verified && !legacy) || !Number.isSafeInteger(m.total_chars) || full.total_chars !== m.total_chars
        || typeof m.content !== "string" || !full.content.startsWith(m.content)) {
      chat.expanded.delete(mid);
      // Rebuild even an unchanged preview so a rejected expansion can be retried.
      chat.snapshot = "invalidated"; // Keep the scroll position of an already loaded chat.
      return m;
    }
    if (legacy) chat.expanded.delete(mid);
    return { ...m, truncated: false, image_refs: full.image_refs,
      content: full.content + (full.truncated ? "\n\n[Message exceeds the daemon's single-message cap]" : "") };
  }
  async function expandT3Message(chat, message, button) {
    const mid = String(message.message_id ?? message.id ?? "");
    if (!mid || button.disabled) return;
    button.disabled = true;
    button.textContent = "Loading full message…";
    try {
      const full = await readHistory(chat.signal, signal => t3Request(chat.path + "/messages/" + encodeURIComponent(mid), null, signal));
      if (typeof full.content !== "string") throw new Error("Missing T3 message");
      if (currentT3() !== chat || chat.removed) return;
      (chat.expanded ??= new Map()).set(mid, full);
      if (chat.loading) chat.repaint = true;
      else await refreshNativeT3(chat, true);
    } catch {
      button.disabled = false;
      button.textContent = "Couldn't load the full message. Try again";
    }
  }

  // Live delegate events (the daemon SSE stream) name the run that changed. The
  // card and strip are then re-read from the canonical /v1 routes.
  const SUBAGENT_CLOCK_TICK_MS = 1000;
  const activeChatStream = () => (isDockedOrch && orchStream) ? orchStream : streamEl;
  const nativeDelegateRequests = new Map();
  let nativeDelegateView = 0;
  window.addEventListener?.("fw:active-thread-changed", () => {
    nativeDelegateView++;
    nativeDelegateRequests.clear();
  });
  async function refreshNativeDelegateCard(taskId) {
    const tid = activeThreadId;
    if (!tid || currentT3() || String(tid).startsWith("t3:")) return false;
    // Unique tokens prevent an old response matching a later request after cleanup.
    const request = Symbol();
    nativeDelegateRequests.set(taskId, request);
    try {
      const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
      const { response, delegate } = await readHistory(null, async signal => {
        const response = await fetch(V1_ROUTES.getDelegatesId.replace("{id}", encodeURIComponent(taskId)),
          { credentials: "same-origin", cache: "no-store", signal });
        return { response, delegate: response.ok ? (await response.json()).delegate : null };
      });
      if (nativeDelegateRequests.get(taskId) !== request || activeThreadId !== tid || currentT3()) return false;
      const stream = activeChatStream();
      const missing = response.status === 404 || response.status === 410;
      if (!missing && (!delegate || delegate.parent_thread_id !== tid ||
          (delegate.id || delegate.task_id || delegate.delegate_id) !== taskId)) return false;
      stream._fwDelegateEpoch = Symbol();
      const paint = snapshotAtMs => {
        if (missing) {
          window.fwThreadTranscript.removeSubagentCard(stream, taskId);
          window.fwSubthreadsTray?.remove?.(stream, tid, taskId);
          return;
        }
        const follow = stream.scrollTop + stream.clientHeight >= stream.scrollHeight;
        // Only running subthreads stay inline; finished ones live in the Subthreads tray alone.
        const card = chatSubagentCard(delegate, false);
        const added = isInlineSubagent(delegate)
          ? window.fwThreadTranscript.upsertSubagentCard(stream, card)
          : (window.fwThreadTranscript.removeSubagentCard(stream, card.dataset.subagentId), false);
        window.fwSubthreadsTray?.upsert(stream, tid, delegate, subthreadTrayOptions(false, { snapshotAtMs }));
        if (added && follow) stream.scrollTop = stream.scrollHeight;
      };
      // A thread switch may still be waiting for its first tray. Keep only the latest change per child.
      stream._fwHistoryChanges?.set(taskId, paint);
      paint();
      return true;
    } finally {
      if (nativeDelegateRequests.get(taskId) === request) nativeDelegateRequests.delete(taskId);
    }
  }
  function onDelegateEvents(changes) {
    window.__fwRefreshOrchSubagentStrip?.();
    const chat = currentT3();
    if (chat) {
      // Older daemons send only task_id and state. Use the last delegate list
      // for known parents, and refresh conservatively for newly spawned tasks.
      let parents;
      const relevant = changes.some(change => {
        let ids = [change.parent_thread_id, change.thread_id].filter(Boolean);
        if (!ids.length) {
          parents ??= new Map(allDelegates.map(d => [d.task_id || d.id || d.delegate_id, d.parent_thread_id]));
          ids = [parents.get(change.task_id)].filter(Boolean);
        }
        return !ids.length || ids.some(id => id === chat.id || id === chat.tid || id === "unknown");
      });
      if (relevant) refreshNativeT3(chat);
      return;
    }
    for (const change of changes) refreshNativeDelegateCard(change.task_id).catch(() => {});
  }
  window.__fwOnDelegateEvents = onDelegateEvents;
  // Events were lost. Re-read the canonical list, and reject when that fails so the
  // stream client retries instead of moving its cursor past the gap.
  async function onStreamResync(delegatesRoute) {
    window.fwEstopBanner?.refresh?.({ preserveError: true }).catch?.(() => {});
    const url = delegatesRoute + "?limit=" + DELEGATE_LIST_LIMIT;
    const items = await pollChatList("delegates", url, false, "resync");
    if (!items) throw new Error("Delegate resync superseded");
    window.__fwRefreshOrchSubagentStrip?.();
    const chat = currentT3();
    if (chat) {
      const refreshed = await refreshNativeT3(chat, true);
      if (refreshed === false && currentT3() === chat && !chat.removed) throw new Error("T3 refresh incomplete");
      return;
    }
    const tid = activeThreadId, view = nativeDelegateView;
    if (!tid || String(tid).startsWith("t3:")) return;
    const stream = activeChatStream();
    const shown = new Set([...stream.querySelectorAll("[data-subagent-id]")].map(card => card.dataset.subagentId));
    const ids = new Set();
    for (const delegate of items) {
      const id = delegate.id || delegate.task_id || delegate.delegate_id;
      if (id && delegate.parent_thread_id === tid && (shown.has(id) || isInlineSubagent(delegate))) ids.add(id);
    }
    // The list is capped. Also reconcile inline cards that have fallen off its last page.
    for (const card of stream.querySelectorAll(".fw-chat-subagent-card[data-subagent-id]")) {
      if (card.dataset.subagentId) ids.add(card.dataset.subagentId);
    }
    const results = await Promise.allSettled([...ids].map(refreshNativeDelegateCard));
    if (view !== nativeDelegateView || activeThreadId !== tid || currentT3()) return;
    if (results.some(result => result.status === "rejected" || result.value === false)) {
      throw new Error("Delegate card refresh incomplete");
    }
  }
  function onOpenRequests(payload) {
    // Kept for runtime_approvals.js, which can load after the first event.
    window.__fwOpenRequestsPayload = payload;
    window.fwOpenRequests?.apply(payload);
  }
  function onLocalReading(payload) {
    if (payload?.snapshot?.estop || payload?.snapshot?.reason === "estop_changed") {
      window.__fwLastEstopEvent = payload;
      window.fwEstopBanner?.handleSseEvent?.(payload);
    }
  }
  function onStreamHeartbeat() {
    window.fwEstopBanner?.handleHeartbeat?.();
  }
  if (!window.FW_DEMO && window.fwDelegateEvents) {
    let delegateStreamConnecting = false;
    window.__fwConnectDelegateEventStream = () => {
      if (window.FW_DEMO || window.fwDemoActive?.() || !window.fwDelegateEvents) return;
      if (window.__fwDelegateEventStream || delegateStreamConnecting) return;
      delegateStreamConnecting = true;
      (async () => {
        try {
          const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
          if (window.fwDemoActive?.() || window.FW_DEMO || window.__fwDelegateEventStream) return;
          window.__fwDelegateEventStream = window.fwDelegateEvents.connect({
            url: V1_ROUTES.getEventsStream,
            onChange: onDelegateEvents,
            onGap: () => {
              threadPolls.delete("delegates");
              nativeDelegateRequests.clear();
              const stream = activeChatStream();
              // A gap invalidates both pending snapshots and the child changes queued before it.
              stream._fwDelegateGap = stream._fwDelegateEpoch = Symbol();
              stream._fwHistoryChanges?.clear();
              fwPanelReadsInvalidate(V1_ROUTES.getDelegates + "?");
            },
            onResync: () => onStreamResync(V1_ROUTES.getDelegates),
            onOpenRequests,
            onLocalReading,
            onHeartbeat: onStreamHeartbeat,
          });
        } finally {
          delegateStreamConnecting = false;
        }
      })().catch(() => {});
    };
    window.__fwConnectDelegateEventStream();
  }
  if (typeof fwVisibleInterval === "function") {
    fwVisibleInterval(() => window.fwThreadTranscript.tickElapsed(activeChatStream()), SUBAGENT_CLOCK_TICK_MS);
  }

  window.__fwCurrentT3 = currentT3;
  window.__fwT3RunningHere = () => {
    const work = currentT3()?.work;
    return Boolean(work && (work.openRun || work.streaming || isRunningStatus(normStatus(work))));
  };
  // The bubble appears at once. History takes it over when T3 returns the message.
  function paintT3Sent(chat) {
    if (currentT3() === chat && !chat.removed) window.fwT3Sent?.paint(chat, activeChatStream());
  }
  // Keep only the digest and opaque request identity between reloads.
  // A lost response is always followed by a receipt lookup, never a new send.
  const pendingT3Replies = new Set();
  const uncertainT3Replies = new Map();
  const MAX_UNCERTAIN_T3_REPLIES = 32;
  const T3_RECEIPTS = "orbis.t3.pending.v1";
  let restoredT3Receipts = false;
  function restoreT3Receipts() {
    if (restoredT3Receipts) return;
    try {
      const entries = JSON.parse(sessionStorage.getItem(T3_RECEIPTS) || "[]");
      if (Array.isArray(entries)) for (const pair of entries.slice(-MAX_UNCERTAIN_T3_REPLIES)) {
        if (!Array.isArray(pair)) continue;
        const [digest, row] = pair;
        if (typeof digest === "string" && /^[a-f0-9]{64}$/.test(digest)
            && typeof row?.id === "string" && /^[a-f0-9-]{32,36}$/.test(row.id)
            && typeof row.legacy === "boolean" && !uncertainT3Replies.has(digest)) {
          const scope = typeof row.scope === "string" && /^[a-f0-9]{64}$/.test(row.scope) ? row.scope : undefined;
          uncertainT3Replies.set(digest, { id: row.id, legacy: row.legacy, scope });
        }
      }
      restoredT3Receipts = true;
    } catch { /* Restricted webviews keep their receipts in memory. */ }
  }
  function rememberT3Receipt(key, receipt) {
    if (receipt) uncertainT3Replies.set(key, receipt);
    else uncertainT3Replies.delete(key);
    try {
      const entries = [...uncertainT3Replies].filter(([id]) => /^[a-f0-9]{64}$/.test(id));
      if (entries.length) sessionStorage.setItem(T3_RECEIPTS, JSON.stringify(entries));
      else sessionStorage.removeItem(T3_RECEIPTS);
    } catch { /* No prompt text or upload names go to storage. */ }
  }
  async function t3ReceiptDigest(value) {
    const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(value));
    return Array.from(new Uint8Array(digest), byte => byte.toString(16).padStart(2, "0")).join("");
  }
  function checkUnconfirmedT3(key) {
    const notice = "Delivery unconfirmed. Check T3 before retrying. Only clear this receipt if you have checked the conversation. Your draft will stay here.";
    if (typeof window.confirm !== "function") window.alert(notice);
    else if (window.confirm(notice + " Clear the receipt without sending?")) rememberT3Receipt(key, null);
    return false;
  }
  function t3DeliveryLabel(result, id) {
    if (result?.accepted !== true || (result.source !== undefined && result.source !== "t3")
        || (result.thread_id !== undefined && result.thread_id !== id)) return "";
    if (result.delivery === undefined || result.delivery === "accepted") return "T3 · Accepted";
    if (result.source !== "t3" || result.thread_id !== id) return "";
    switch (result.delivered_mode ?? result.delivery) {
      case "steered": return "T3 · Steered";
      case "queued": return "T3 · Queued";
      case "started": return "T3 · Started";
      default: return "";
    }
  }

